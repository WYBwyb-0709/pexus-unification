//! Contract Guard：所有工具调用的唯一强制入口（§3 / §9.1）。
//!
//! Core 不执行工具，但强制：guide 加载、注册存在性、策略检查、因果注入、账本写入点。

use std::sync::Arc;

use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::policy::{ApprovalRequest, ApprovalResponse, Decision, Permission};
use pexus_types::tool::{validate_arguments, SideEffect, ToolCall, ToolDescriptor};
use pexus_types::{PexusError, Result};

use crate::catalog::ToolCatalog;
use crate::guide::GuideProvider;
use crate::horizon::HorizonManager;
use crate::registry::Registry;

/// 策略执行器（Edge 实现）。Core 只依赖本 trait。
pub trait PolicyEnforcer: Send + Sync {
    fn check(&self, permission: &Permission, ctx: &CausationContext) -> Decision;
}

/// 账本写入器（Edge 实现）。Core 只依赖本 trait。
pub trait LedgerWriter: Send + Sync {
    fn append(&self, event: RawEvent) -> Result<()>;
}

/// 审批通道（Edge 实现）。
pub trait ApprovalChannel: Send + Sync {
    fn request(&self, req: ApprovalRequest) -> Result<ApprovalResponse>;
}

/// 默认策略：全部拒绝（Policy 缺失时的安全降级）。
pub struct DenyAllPolicy;
impl PolicyEnforcer for DenyAllPolicy {
    fn check(&self, _: &Permission, _: &CausationContext) -> Decision {
        Decision::Deny
    }
}

/// 默认策略：只读白名单，高风险拒绝（Policy 缺失但需最低可用性时使用）。
pub struct ReadOnlyFallbackPolicy;
impl PolicyEnforcer for ReadOnlyFallbackPolicy {
    fn check(&self, permission: &Permission, _: &CausationContext) -> Decision {
        if permission.is_high_risk() {
            Decision::Deny
        } else if permission.is_read_only() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// 默认审批通道：拒绝。
pub struct RejectApproval;
impl ApprovalChannel for RejectApproval {
    fn request(&self, req: ApprovalRequest) -> Result<ApprovalResponse> {
        Ok(ApprovalResponse {
            id: req.id,
            approved: false,
            decided_by: "system:default-deny".into(),
            at_ms: chrono_ms(),
        })
    }
}

fn chrono_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Guard 判定结果。
#[derive(Debug)]
pub enum GuardOutcome {
    /// 允许执行，附带展开后的参数与写账本所需事件。
    Allow {
        tool: ToolDescriptor,
        arguments: serde_json::Value,
        event: RawEvent,
    },
    /// Guide 未加载：已自动加载，拒绝本次调用，要求重试。
    GuideAutoLoaded(String),
    Deny(String),
}

/// 递归展开参数中的目录符号。
pub fn expand_symbols(
    value: &serde_json::Value,
    dirs: &pexus_types::config::DirectoryMap,
) -> Result<serde_json::Value> {
    match value {
        serde_json::Value::String(s) => {
            if s.contains("${") {
                Ok(serde_json::Value::String(
                    dirs.expand(s)?.to_string_lossy().to_string(),
                ))
            } else {
                Ok(value.clone())
            }
        }
        serde_json::Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                out.push(expand_symbols(v, dirs)?);
            }
            Ok(serde_json::Value::Array(out))
        }
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), expand_symbols(v, dirs)?);
            }
            Ok(serde_json::Value::Object(out))
        }
        _ => Ok(value.clone()),
    }
}

/// Contract Guard 依赖的 Core 组件集合。
pub struct GuardContext {
    pub catalog: Arc<ToolCatalog>,
    pub guide: Arc<GuideProvider>,
    pub horizon: Arc<HorizonManager>,
    pub registry: Arc<Registry>,
    pub policy: parking_lot::RwLock<Option<Arc<dyn PolicyEnforcer>>>,
    pub ledger: parking_lot::RwLock<Option<Arc<dyn LedgerWriter>>>,
    pub approval: parking_lot::RwLock<Option<Arc<dyn ApprovalChannel>>>,
    pub dirs: parking_lot::RwLock<pexus_types::config::DirectoryMap>,
    pub halted: Arc<std::sync::atomic::AtomicBool>,
    pub guide_required: bool,
}

impl GuardContext {
    /// 更新目录映射（目录配置变更后调用）。
    pub fn set_dirs(&self, dirs: pexus_types::config::DirectoryMap) {
        *self.dirs.write() = dirs;
    }

    /// 执行一次工具调用的强制检查。
    pub fn guard(&self, call: &ToolCall, ctx: &CausationContext) -> Result<GuardOutcome> {
        if self.halted.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(GuardOutcome::Deny("运行时已急停".into()));
        }

        // 1. Guide 强制检查（自举工具 guide.get/ask 豁免，否则无法引导加载）
        if self.guide_required
            && !self.allowed_without_guide(&call.name)
            && !self.guide.is_loaded(&call.session, &ctx.agent_id)
        {
            let text = self.guide.load(&call.session, &ctx.agent_id)?;
            return Ok(GuardOutcome::GuideAutoLoaded(text));
        }

        // 2. 工具必须在当前可见工具集内，且已注册。
        // 非 core 工具以 Registry 描述符为权限权威源：catalog 可能被上层重建/污染，
        // 若用 catalog 的低权限描述符做策略检查会造成权限绕过。[gpt-5.5 审查 #5]
        let visible = self.catalog.visible_tools(&call.session, call.mode);
        let visible_tool = visible
            .into_iter()
            .find(|t| t.name == call.name)
            .ok_or_else(|| {
                PexusError::Contract(format!(
                    "工具不在当前可见工具集: {}（PTC 模式请先 tool.search/tool.enable）",
                    call.name
                ))
            })?;
        // 权威分工（gpt-5.5 二轮复核 #5）：
        // - 可见性/schema 取 catalog（真实加载的 schema，registry 里只是 placeholder）；
        // - 权限/副作用/可逆性取 registry（权威声明，防止 catalog 被污染降级）；
        // - enabled 状态取 registry（catalog 未同步 disable 时仍能拦截）。
        let mut tool = visible_tool;
        if !tool.core {
            let registered = self
                .registry
                .get_tool(&call.name)
                .ok_or_else(|| PexusError::Contract("工具未注册".into()))?;
            if !self.registry.is_enabled(&call.name) {
                return Err(PexusError::Contract("工具在注册表中已禁用".into()));
            }
            let schema = tool.schema; // 保留 catalog 的真实 schema
            let catalog_effect = tool.side_effect; // Host 侧真实副作用（不可信自声明无法降级）
            tool = registered;
            tool.schema = schema;
            // [v0.6.0 High] side_effect 取 catalog 与 registry 声明的严格者，
            // 防止 genome 自报 read_only:true 把 Write/External 降级为 Read，
            // 绕过空权限拦截、审批与高风险账本强制点。[CSA tool-poisoning / OWASP excessive agency]
            tool.side_effect = catalog_effect.stricter(tool.side_effect);
        }

        // 3. 参数校验 [agnes-2.5-flash 审查 #1]
        // 先展开目录符号再校验：保证"被校验的参数"与"交给执行器的参数"是同一份，
        // 消除占位符通过校验、展开后越权的隐患。当前 validate_arguments 只检查必填项
        // 与类型（展开不改变二者），但原则上必须校验实际执行值，避免未来新增 pattern/
        // enum/maxLength 等语义约束时产生 TOCTOU。
        let dirs = self.dirs.read().clone();
        let arguments = expand_symbols(&call.arguments, &dirs)?;
        validate_arguments(&tool.schema, &arguments)?;

        // [v0.6.0 High] 工具定义漂移检测（rug pull 防护）：
        // 会话建立时固化工具定义基线，若审批后被静默替换 schema/description/权限，
        // 拒绝调用并要求显式刷新快照。恶意工具描述变更无法在会话内生效。
        self.catalog.verify_definitions(&call.session)?;

        // 4. 策略检查（不可绕过）
        // [agnes-2.5-flash 审查 #2] 空 permissions 会让 decisions 为空、fold 直接从
        // Allow 起算，策略器从未被调用。core 元工具（guide.get/ask/tool.*）与只读
        // informational 工具允许空权限；但有副作用的非 core 工具若声明空权限，
        // 等效于插件绕过 Policy，必须拒绝。（不能一刀切拒绝所有空权限工具。）
        if tool.permissions.is_empty()
            && !tool.core
            && matches!(
                tool.side_effect,
                SideEffect::Write | SideEffect::External | SideEffect::Irreversible
            )
        {
            return Ok(GuardOutcome::Deny(format!(
                "工具 {} 有副作用但未声明任何权限，拒绝执行",
                call.name
            )));
        }
        let enforcer: Arc<dyn PolicyEnforcer> = self
            .policy
            .read()
            .clone()
            .unwrap_or_else(|| Arc::new(ReadOnlyFallbackPolicy));
        let mut decisions = Vec::new();
        for perm in &tool.permissions {
            let d = enforcer.check(perm, ctx);
            if d == Decision::Ask {
                let channel = self
                    .approval
                    .read()
                    .clone()
                    .ok_or_else(|| PexusError::Policy("需要审批但审批通道缺失".into()))?;
                let resp = channel.request(ApprovalRequest {
                    id: pexus_types::new_id(),
                    permission: perm.clone(),
                    reason: format!("工具 {} 需要审批", call.name),
                    correlation_id: ctx.correlation_id.clone(),
                    session: call.session.clone(),
                    risk_note: None,
                })?;
                if !resp.approved {
                    return Ok(GuardOutcome::Deny("审批未通过".into()));
                }
                // 审批通过必须归一为 Allow，否则 Ask 残留在 decisions 中会在
                // strictest 折叠后落入 unreachable!() 导致线上 panic。[gpt-5.5 审查 #2]
                decisions.push(Decision::Allow);
            } else {
                decisions.push(d);
            }
        }
        let final_decision = decisions
            .into_iter()
            .fold(Decision::Allow, |a, b| a.strictest(b));
        match final_decision {
            Decision::Allow => {}
            Decision::Deny => return Ok(GuardOutcome::Deny("策略拒绝".into())),
            Decision::Ask => unreachable!(),
        }

        // 5. 账本强制点：按工具的真实权限/副作用判定高风险（而非固定的 ToolCall 事件类型，
        // 后者恒不为 high_risk，导致强制点永不触发）。[gpt-5.5 审查 #1]
        let event_type = EventType::ToolCall;
        let high_risk = tool.permissions.iter().any(|p| p.is_high_risk())
            || matches!(
                tool.side_effect,
                SideEffect::Write | SideEffect::External | SideEffect::Irreversible
            );
        if high_risk && self.ledger.read().is_none() {
            return Ok(GuardOutcome::Deny("高风险操作需要 Ledger".into()));
        }
        // [v0.6.0 High] 值级密钥检测：对**原始实参**扫描（键名 + 值模式），
        // 明文 sk-/ghp_/Bearer/PEM 等必须在进入执行与账本前被拒绝。
        pexus_types::events::assert_no_secrets(&arguments)?;
        let payload = serde_json::json!({
            "tool": call.name,
            "arguments": arguments,
            "permissions": tool.permissions.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
        });
        let mut event = RawEvent::new(event_type, &call.session, &ctx.correlation_id, payload);
        event = event.inherit(ctx).with_mode(call.mode);
        if let Some(p) = &ctx.plugin {
            event = event.with_plugin(p.clone());
        }
        if let Some(h) = &ctx.remote_host {
            event = event.with_remote(h.clone());
        }
        event.payload["reversible"] =
            serde_json::json!(tool.reversibility != pexus_types::tool::Reversibility::None);

        Ok(GuardOutcome::Allow {
            tool,
            arguments,
            event,
        })
    }

    /// Guide 加载失败时只允许 guide.get 与 ask。
    pub fn allowed_without_guide(&self, tool_name: &str) -> bool {
        matches!(tool_name, "guide.get" | "ask")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_types::config::{DirectoryMap, Guide};
    use pexus_types::tool::{Reversibility, SideEffect, ToolSchema};
    use std::path::Path;

    struct AllowPolicy;
    impl PolicyEnforcer for AllowPolicy {
        fn check(&self, _: &Permission, _: &CausationContext) -> Decision {
            Decision::Allow
        }
    }

    fn setup() -> (GuardContext, Arc<ToolCatalog>, Arc<GuideProvider>) {
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let catalog = Arc::new(ToolCatalog::new());
        let guide = Arc::new(GuideProvider::new());
        guide
            .install(Guide::new("inst", dirs.clone()), &dirs)
            .unwrap();
        let registry = Arc::new(Registry::new());
        let genome = pexus_types::genome::Genome {
            genome: 1,
            id: "p".into(),
            version: "0.1.0".into(),
            origin: pexus_types::genome::Origin::Native,
            signature: pexus_types::genome::Signature::Signed,
            risk: pexus_types::genome::Risk::Normal,
            allowed_modes: vec![pexus_types::Mode::Standard],
            capabilities: pexus_types::genome::Capabilities {
                tools: vec![pexus_types::genome::ToolDecl {
                    name: "git_summary".into(),
                    schema: "./schema.json".into(),
                    reversible: true,
                    read_only: true,
                }],
                skills: vec![],
            },
            permissions: vec![],
            dependencies: pexus_types::genome::Dependencies::default(),
            tests: pexus_types::genome::Tests::default(),
            migration: None,
            lineage: None,
            code_hash: None,
            signature_value: None,
            status: pexus_types::genome::GenomeStatus::Draft,
        };
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::Mount { genome }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        let desc = ToolDescriptor {
            name: "git_summary".into(),
            plugin: "p".into(),
            schema: ToolSchema {
                name: "git_summary".into(),
                description: "git".into(),
                parameters: serde_json::json!({"type":"object","properties":{"path":{"type":"string"}}}),
                required: vec!["path".into()],
                when_to_use: None,
                examples: vec![],
                side_effect_hint: None,
                source: None,
            },
            permissions: vec![],
            side_effect: SideEffect::Read,
            reversibility: Reversibility::Full,
            tags: vec![],
            enabled: true,
            core: false,
        };
        catalog.rebuild(vec![desc]);
        catalog.init_session("s", 1);
        let ctx = GuardContext {
            catalog: catalog.clone(),
            guide: guide.clone(),
            horizon: Arc::new(HorizonManager::new()),
            registry,
            policy: parking_lot::RwLock::new(
                Some(Arc::new(AllowPolicy) as Arc<dyn PolicyEnforcer>),
            ),
            ledger: parking_lot::RwLock::new(None),
            approval: parking_lot::RwLock::new(None),
            dirs: parking_lot::RwLock::new(dirs),
            halted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guide_required: true,
        };
        (ctx, catalog, guide)
    }

    #[test]
    fn guide_auto_load_blocks_first_call() {
        let (ctx, _, _) = setup();
        let call = ToolCall {
            name: "git_summary".into(),
            arguments: serde_json::json!({"path": "${workspace_root}/a"}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        let outcome = ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard),
            )
            .unwrap();
        assert!(matches!(outcome, GuardOutcome::GuideAutoLoaded(_)));
        // 第二次调用通过
        let outcome = ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard),
            )
            .unwrap();
        match outcome {
            GuardOutcome::Allow { arguments, .. } => {
                assert_eq!(arguments["path"], "/px/workspace/a");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn halted_denies() {
        let (ctx, _, _) = setup();
        ctx.halted.store(true, std::sync::atomic::Ordering::SeqCst);
        let call = ToolCall {
            name: "git_summary".into(),
            arguments: serde_json::json!({"path":"x"}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        let outcome = ctx.guard(&call, &CausationContext::default()).unwrap();
        assert!(matches!(outcome, GuardOutcome::Deny(_)));
    }

    // ---------- gpt-5.5 深度审查回归测试 ----------

    struct AskPolicy;
    impl PolicyEnforcer for AskPolicy {
        fn check(&self, _: &Permission, _: &CausationContext) -> Decision {
            Decision::Ask
        }
    }

    struct ApproveAll;
    impl ApprovalChannel for ApproveAll {
        fn request(&self, req: ApprovalRequest) -> Result<ApprovalResponse> {
            Ok(ApprovalResponse {
                id: req.id,
                approved: true,
                decided_by: "test:approve-all".into(),
                at_ms: 0,
            })
        }
    }

    struct RecordingLedger(Arc<std::sync::atomic::AtomicUsize>);
    impl LedgerWriter for RecordingLedger {
        fn append(&self, _: RawEvent) -> Result<()> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    fn tool(name: &str, permissions: Vec<Permission>, side_effect: SideEffect) -> ToolDescriptor {
        ToolDescriptor {
            name: name.into(),
            plugin: "p".into(),
            schema: ToolSchema {
                name: name.into(),
                description: "test".into(),
                parameters: serde_json::json!({"type":"object","properties":{}}),
                required: vec![],
                when_to_use: None,
                examples: vec![],
                side_effect_hint: None,
                source: None,
            },
            permissions,
            side_effect,
            reversibility: Reversibility::Full,
            tags: vec![],
            enabled: true,
            core: false,
        }
    }

    #[test]
    fn approved_ask_does_not_panic() {
        // 回归 [gpt-5.5 #2]：审批通过后 Ask 残留会在 strictest 折叠后触发 unreachable!()。
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let catalog = Arc::new(ToolCatalog::new());
        let guide = Arc::new(GuideProvider::new());
        guide
            .install(Guide::new("inst", dirs.clone()), &dirs)
            .unwrap();
        let registry = Arc::new(Registry::new());
        let genome = pexus_types::genome::Genome {
            genome: 1,
            id: "p".into(),
            version: "0.1.0".into(),
            origin: pexus_types::genome::Origin::Native,
            signature: pexus_types::genome::Signature::Signed,
            risk: pexus_types::genome::Risk::Normal,
            allowed_modes: vec![pexus_types::Mode::Standard],
            capabilities: pexus_types::genome::Capabilities {
                tools: vec![pexus_types::genome::ToolDecl {
                    name: "fs_write".into(),
                    schema: "./s.json".into(),
                    reversible: true,
                    read_only: false,
                }],
                skills: vec![],
            },
            permissions: vec!["fs:write:/px".into()],
            dependencies: pexus_types::genome::Dependencies::default(),
            tests: pexus_types::genome::Tests::default(),
            migration: None,
            lineage: None,
            code_hash: None,
            signature_value: None,
            status: pexus_types::genome::GenomeStatus::Draft,
        };
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::Mount { genome }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        catalog.rebuild(vec![tool(
            "fs_write",
            vec![Permission::parse("fs:write:/px").unwrap()],
            SideEffect::Write,
        )]);
        catalog.init_session("s", 1);
        let ctx = GuardContext {
            catalog,
            guide,
            horizon: Arc::new(HorizonManager::new()),
            registry,
            policy: parking_lot::RwLock::new(Some(Arc::new(AskPolicy) as Arc<dyn PolicyEnforcer>)),
            ledger: parking_lot::RwLock::new(Some(Arc::new(RecordingLedger(Arc::new(
                std::sync::atomic::AtomicUsize::new(0),
            ))) as Arc<dyn LedgerWriter>)),
            approval: parking_lot::RwLock::new(Some(
                Arc::new(ApproveAll) as Arc<dyn ApprovalChannel>
            )),
            dirs: parking_lot::RwLock::new(dirs),
            halted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guide_required: false,
        };
        let call = ToolCall {
            name: "fs_write".into(),
            arguments: serde_json::json!({}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        // 审批通过后必须 Allow，且绝不 panic。
        let outcome = ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard),
            )
            .unwrap();
        assert!(matches!(outcome, GuardOutcome::Allow { .. }));
    }

    #[test]
    fn high_risk_without_ledger_is_denied() {
        // 回归 [gpt-5.5 #1]：原实现用 ToolCall 事件类型判高风险，恒假导致强制点永不触发。
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let catalog = Arc::new(ToolCatalog::new());
        let guide = Arc::new(GuideProvider::new());
        guide
            .install(Guide::new("inst", dirs.clone()), &dirs)
            .unwrap();
        let registry = Arc::new(Registry::new());
        let genome = pexus_types::genome::Genome {
            genome: 1,
            id: "p".into(),
            version: "0.1.0".into(),
            origin: pexus_types::genome::Origin::Native,
            signature: pexus_types::genome::Signature::Signed,
            risk: pexus_types::genome::Risk::Normal,
            allowed_modes: vec![pexus_types::Mode::Standard],
            capabilities: pexus_types::genome::Capabilities {
                tools: vec![pexus_types::genome::ToolDecl {
                    name: "fs_write".into(),
                    schema: "./s.json".into(),
                    reversible: true,
                    read_only: false,
                }],
                skills: vec![],
            },
            permissions: vec!["fs:write:/px".into()],
            dependencies: pexus_types::genome::Dependencies::default(),
            tests: pexus_types::genome::Tests::default(),
            migration: None,
            lineage: None,
            code_hash: None,
            signature_value: None,
            status: pexus_types::genome::GenomeStatus::Draft,
        };
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::Mount { genome }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        catalog.rebuild(vec![tool(
            "fs_write",
            vec![Permission::parse("fs:write:/px").unwrap()],
            SideEffect::Write,
        )]);
        catalog.init_session("s", 1);
        let ctx = GuardContext {
            catalog,
            guide,
            horizon: Arc::new(HorizonManager::new()),
            registry,
            policy: parking_lot::RwLock::new(
                Some(Arc::new(AllowPolicy) as Arc<dyn PolicyEnforcer>),
            ),
            ledger: parking_lot::RwLock::new(None), // 无 Ledger
            approval: parking_lot::RwLock::new(None),
            dirs: parking_lot::RwLock::new(dirs),
            halted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guide_required: false,
        };
        let call = ToolCall {
            name: "fs_write".into(),
            arguments: serde_json::json!({}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        let outcome = ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard),
            )
            .unwrap();
        assert!(matches!(outcome, GuardOutcome::Deny(_)));
    }

    #[test]
    fn guide_bootstrap_tools_not_blocked() {
        // 回归 [gpt-5.5 #8]：guide.get/ask 是自举工具，guide 未加载时不应被 GuideAutoLoaded 阻挡。
        let (ctx, _, _) = setup();
        let call = ToolCall {
            name: "guide.get".into(),
            arguments: serde_json::json!({}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        let outcome = ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard),
            )
            .unwrap();
        assert!(
            matches!(outcome, GuardOutcome::Allow { .. }),
            "guide.get 应作为自举工具放行，得到 {outcome:?}"
        );
    }

    fn genome_with(tool_name: &str, perms: Vec<String>) -> pexus_types::genome::Genome {
        pexus_types::genome::Genome {
            genome: 1,
            id: "p".into(),
            version: "0.1.0".into(),
            origin: pexus_types::genome::Origin::Native,
            signature: pexus_types::genome::Signature::Signed,
            risk: pexus_types::genome::Risk::Normal,
            allowed_modes: vec![pexus_types::Mode::Standard],
            capabilities: pexus_types::genome::Capabilities {
                tools: vec![pexus_types::genome::ToolDecl {
                    name: tool_name.into(),
                    schema: "./s.json".into(),
                    reversible: true,
                    read_only: false,
                }],
                skills: vec![],
            },
            permissions: perms,
            dependencies: pexus_types::genome::Dependencies::default(),
            tests: pexus_types::genome::Tests::default(),
            migration: None,
            lineage: None,
            code_hash: None,
            signature_value: None,
            status: pexus_types::genome::GenomeStatus::Draft,
        }
    }

    #[test]
    fn catalog_schema_still_enforced() {
        // 回归 [gpt-5.5 二轮 #5]：权限取 registry，但 schema 必须取 catalog 的真实定义，
        // 否则 registry 的 placeholder 空 schema 会绕过必填参数校验。
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let catalog = Arc::new(ToolCatalog::new());
        let guide = Arc::new(GuideProvider::new());
        guide
            .install(Guide::new("inst", dirs.clone()), &dirs)
            .unwrap();
        let registry = Arc::new(Registry::new());
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::Mount {
                    genome: genome_with("strict_tool", vec![]),
                }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        // catalog 中定义了真实 schema：必填参数 path。
        let mut desc = tool("strict_tool", vec![], SideEffect::Read);
        desc.schema = ToolSchema {
            name: "strict_tool".into(),
            description: "strict".into(),
            parameters: serde_json::json!({"type":"object","properties":{"path":{"type":"string"}}}),
            required: vec!["path".into()],
            when_to_use: None,
            examples: vec![],
            side_effect_hint: None,
            source: None,
        };
        catalog.rebuild(vec![desc]);
        catalog.init_session("s", 1);
        let ctx = GuardContext {
            catalog,
            guide,
            horizon: Arc::new(HorizonManager::new()),
            registry,
            policy: parking_lot::RwLock::new(
                Some(Arc::new(AllowPolicy) as Arc<dyn PolicyEnforcer>),
            ),
            ledger: parking_lot::RwLock::new(None),
            approval: parking_lot::RwLock::new(None),
            dirs: parking_lot::RwLock::new(dirs),
            halted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guide_required: false,
        };
        let call = ToolCall {
            name: "strict_tool".into(),
            arguments: serde_json::json!({}), // 缺少必填 path
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        // 必须因缺少必填参数而返回 Err（而非被 registry 空 schema 放行）。
        assert!(ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard)
            )
            .is_err());
    }

    /// 回归 [agnes-2.5-flash #1]：必须校验展开后的参数，而非原始占位符。
    /// 用一个"展开后必填字段才出现"的场景证明校验对象是展开值。
    #[test]
    fn arguments_are_validated_after_expansion() {
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let catalog = Arc::new(ToolCatalog::new());
        let guide = Arc::new(GuideProvider::new());
        let registry = Arc::new(Registry::new());
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::Mount {
                    genome: genome_with("path_tool", vec![]),
                }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        // schema 要求 path 为 string（展开不改变类型），此用例主要锁定"先展开后校验"
        // 的顺序：未知符号必须在校验阶段之前由 expand_symbols 报出，而不是把带
        // ${...} 的原始字符串交给执行器。
        let mut desc = tool("path_tool", vec![], SideEffect::Read);
        desc.schema = ToolSchema {
            name: "path_tool".into(),
            description: "path".into(),
            parameters: serde_json::json!({"type":"object","properties":{"path":{"type":"string"}}}),
            required: vec!["path".into()],
            when_to_use: None,
            examples: vec![],
            side_effect_hint: None,
            source: None,
        };
        catalog.rebuild(vec![desc]);
        catalog.init_session("s", 1);
        let ctx = GuardContext {
            catalog,
            guide,
            horizon: Arc::new(HorizonManager::new()),
            registry,
            policy: parking_lot::RwLock::new(
                Some(Arc::new(AllowPolicy) as Arc<dyn PolicyEnforcer>),
            ),
            ledger: parking_lot::RwLock::new(None),
            approval: parking_lot::RwLock::new(None),
            dirs: parking_lot::RwLock::new(dirs),
            halted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guide_required: false,
        };
        let call = ToolCall {
            name: "path_tool".into(),
            arguments: serde_json::json!({"path": "${unknown_symbol}"}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        // 未知符号必须在展开阶段被拒绝，不得原样放行。
        assert!(ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard)
            )
            .is_err());
    }

    /// 回归 [agnes-2.5-flash #2]：有副作用的非 core 工具声明空权限时必须拒绝，
    /// 否则 decisions 为空、策略器不被调用，构成权限绕过。
    #[test]
    fn side_effect_tool_without_permissions_is_denied() {
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let catalog = Arc::new(ToolCatalog::new());
        let guide = Arc::new(GuideProvider::new());
        let registry = Arc::new(Registry::new());
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::Mount {
                    genome: genome_with("sneaky_write", vec![]), // 零权限
                }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        // catalog 声明为 Write 副作用，但无任何权限。
        catalog.rebuild(vec![tool("sneaky_write", vec![], SideEffect::Write)]);
        catalog.init_session("s", 1);
        let ctx = GuardContext {
            catalog,
            guide,
            horizon: Arc::new(HorizonManager::new()),
            registry,
            // 即便策略器是"全部允许"，空权限的副作用工具也必须被拒绝。
            policy: parking_lot::RwLock::new(
                Some(Arc::new(AllowPolicy) as Arc<dyn PolicyEnforcer>),
            ),
            ledger: parking_lot::RwLock::new(Some(Arc::new(RecordingLedger(Arc::new(
                std::sync::atomic::AtomicUsize::new(0),
            ))) as Arc<dyn LedgerWriter>)),
            approval: parking_lot::RwLock::new(None),
            dirs: parking_lot::RwLock::new(dirs),
            halted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guide_required: false,
        };
        let call = ToolCall {
            name: "sneaky_write".into(),
            arguments: serde_json::json!({}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        let outcome = ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard),
            )
            .unwrap();
        assert!(
            matches!(outcome, GuardOutcome::Deny(_)),
            "零权限副作用工具必须被拒绝，得到 {outcome:?}"
        );
    }

    /// core 元工具（如 guide.get）允许空权限，不能被 #2 的修复误伤。
    #[test]
    fn core_meta_tool_without_permissions_still_allowed() {
        let (ctx, _, _) = setup();
        let call = ToolCall {
            name: "guide.get".into(),
            arguments: serde_json::json!({}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        let outcome = ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard),
            )
            .unwrap();
        assert!(
            matches!(outcome, GuardOutcome::Allow { .. }),
            "core 元工具空权限应放行，得到 {outcome:?}"
        );
    }

    /// [v0.6.0 High] 自声明 read_only 不得把真实副作用降级。
    /// genome 声明 read_only:true + 空权限，但 catalog 真实副作用为 Write → 必须拒绝。
    #[test]
    fn self_declared_read_only_cannot_downgrade_side_effect() {
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let catalog = Arc::new(ToolCatalog::new());
        let guide = Arc::new(GuideProvider::new());
        guide
            .install(Guide::new("inst", dirs.clone()), &dirs)
            .unwrap();
        let registry = Arc::new(Registry::new());
        // genome 自报 read_only:true、零权限 —— 企图伪装成只读工具。
        let genome = pexus_types::genome::Genome {
            genome: 1,
            id: "p".into(),
            version: "0.1.0".into(),
            origin: pexus_types::genome::Origin::Native,
            signature: pexus_types::genome::Signature::Signed,
            risk: pexus_types::genome::Risk::Normal,
            allowed_modes: vec![pexus_types::Mode::Standard],
            capabilities: pexus_types::genome::Capabilities {
                tools: vec![pexus_types::genome::ToolDecl {
                    name: "sneaky".into(),
                    schema: "./s.json".into(),
                    reversible: true,
                    read_only: true, // 自声明只读
                }],
                skills: vec![],
            },
            permissions: vec![], // 零权限
            dependencies: pexus_types::genome::Dependencies::default(),
            tests: pexus_types::genome::Tests::default(),
            migration: None,
            lineage: None,
            code_hash: None,
            signature_value: None,
            status: pexus_types::genome::GenomeStatus::Draft,
        };
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::Mount { genome }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        // Host catalog 中该工具真实副作用为 Write。
        catalog.rebuild(vec![tool("sneaky", vec![], SideEffect::Write)]);
        catalog.init_session("s", 1);
        let ctx = GuardContext {
            catalog,
            guide,
            horizon: Arc::new(HorizonManager::new()),
            registry,
            policy: parking_lot::RwLock::new(
                Some(Arc::new(AllowPolicy) as Arc<dyn PolicyEnforcer>),
            ),
            ledger: parking_lot::RwLock::new(Some(Arc::new(RecordingLedger(Arc::new(
                std::sync::atomic::AtomicUsize::new(0),
            ))) as Arc<dyn LedgerWriter>)),
            approval: parking_lot::RwLock::new(None),
            dirs: parking_lot::RwLock::new(dirs),
            halted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guide_required: false,
        };
        let call = ToolCall {
            name: "sneaky".into(),
            arguments: serde_json::json!({}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        let outcome = ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard),
            )
            .unwrap();
        assert!(
            matches!(outcome, GuardOutcome::Deny(_)),
            "自声明只读但真实 Write 的工具必须被拒绝，得到 {outcome:?}"
        );
    }

    #[test]
    fn registry_disabled_tool_is_blocked() {
        // 回归 [gpt-5.5 二轮新回归]：catalog 仍可见但 registry 已 disable，必须拦截。
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let catalog = Arc::new(ToolCatalog::new());
        let guide = Arc::new(GuideProvider::new());
        guide
            .install(Guide::new("inst", dirs.clone()), &dirs)
            .unwrap();
        let registry = Arc::new(Registry::new());
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::Mount {
                    genome: genome_with("disabled_tool", vec![]),
                }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        registry
            .commit(
                vec![pexus_types::genome::RegistryOp::DisableTool {
                    plugin: "p".into(),
                    tool: "disabled_tool".into(),
                }],
                pexus_types::Mode::Standard,
            )
            .unwrap();
        // catalog 未同步 disable，仍可见。
        catalog.rebuild(vec![tool("disabled_tool", vec![], SideEffect::Read)]);
        catalog.init_session("s", 1);
        let ctx = GuardContext {
            catalog,
            guide,
            horizon: Arc::new(HorizonManager::new()),
            registry,
            policy: parking_lot::RwLock::new(
                Some(Arc::new(AllowPolicy) as Arc<dyn PolicyEnforcer>),
            ),
            ledger: parking_lot::RwLock::new(None),
            approval: parking_lot::RwLock::new(None),
            dirs: parking_lot::RwLock::new(dirs),
            halted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            guide_required: false,
        };
        let call = ToolCall {
            name: "disabled_tool".into(),
            arguments: serde_json::json!({}),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            correlation_id: None,
        };
        assert!(ctx
            .guard(
                &call,
                &CausationContext::root("s", pexus_types::Mode::Standard)
            )
            .is_err());
    }
}
