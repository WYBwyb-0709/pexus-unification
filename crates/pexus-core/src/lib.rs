//! # pexus-core
//!
//! PEXUS Core：语义契约与最小运行时。Core 不执行工具，但强制所有调用点。
//! Lean 形式化见 `lean/Pexus/`；本 crate 中的不变量与形式化模型一一对应。

pub mod bus;
pub mod catalog;
pub mod guard;
pub mod guide;
pub mod horizon;
pub mod registry;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use pexus_types::config::{Guide, GuideSection, RuntimeConfig};
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::tool::ToolCall;
use pexus_types::{Mode, PexusError, Result};

use bus::{BusEvent, EventBus};
use catalog::ToolCatalog;
use guard::{ApprovalChannel, GuardContext, GuardOutcome, LedgerWriter, PolicyEnforcer};
use guide::GuideProvider;
use horizon::HorizonManager;
use registry::Registry;

/// Core 授权结果。真正的工具执行由 Runtime/Plugin 完成。
#[derive(Debug)]
pub enum Authorization {
    /// 允许执行。附带写账本事件。
    Ready {
        tool: pexus_types::ToolDescriptor,
        arguments: serde_json::Value,
        event: RawEvent,
    },
    /// Guide 已自动加载，本次调用被拒绝，要求重试。
    GuideLoaded(String),
    /// 拒绝。
    Denied(String),
}

impl Authorization {
    pub fn is_ready(&self) -> bool {
        matches!(self, Authorization::Ready { .. })
    }
}

/// PEXUS Core 实例。
pub struct Core {
    pub config: RuntimeConfig,
    pub registry: Arc<Registry>,
    pub catalog: Arc<ToolCatalog>,
    pub horizon: Arc<HorizonManager>,
    pub guide: Arc<GuideProvider>,
    pub bus: Arc<EventBus>,
    pub guard: GuardContext,
    halted: Arc<AtomicBool>,
}

impl Core {
    pub fn new(config: RuntimeConfig) -> Result<Arc<Self>> {
        for path in config.directories.values.values() {
            std::fs::create_dir_all(path)
                .map_err(|e| PexusError::Io(format!("创建目录 {} 失败: {e}", path.display())))?;
        }

        let registry = Arc::new(Registry::new());
        let catalog = Arc::new(ToolCatalog::new());
        let horizon = Arc::new(HorizonManager::new());
        let guide = Arc::new(GuideProvider::new());
        let bus = Arc::new(EventBus::new());
        let halted = Arc::new(AtomicBool::new(false));

        let guard = GuardContext {
            catalog: catalog.clone(),
            guide: guide.clone(),
            horizon: horizon.clone(),
            registry: registry.clone(),
            policy: parking_lot::RwLock::new(None),
            ledger: parking_lot::RwLock::new(None),
            approval: parking_lot::RwLock::new(None),
            dirs: parking_lot::RwLock::new(config.directories.clone()),
            halted: halted.clone(),
            guide_required: config.guide_required,
        };

        let core = Arc::new(Self {
            config,
            registry,
            catalog,
            horizon,
            guide,
            bus,
            guard,
            halted,
        });

        let mut g = Guide::new(&core.config.instance_id, core.config.directories.clone());
        g.sections.push(GuideSection {
            title: "Pexus Unification Guide".into(),
            content: "本实例由 Core 签名。工具调用前必须加载本 Guide。".into(),
        });
        g.sections.push(GuideSection {
            title: "quickstart".into(),
            content: "1) guide.get 2) tool.search 3) tool.enable 4) 调用工具".into(),
        });
        g.sections.push(GuideSection {
            title: "安全约束".into(),
            content: "危险操作需 Policy 审批；OpaqueCall 整体审批；急停全局生效。".into(),
        });
        core.guide.install(g, &core.config.directories)?;
        Ok(core)
    }

    pub fn set_policy(&self, policy: Arc<dyn PolicyEnforcer>) {
        *self.guard.policy.write() = Some(policy);
    }

    pub fn set_ledger(&self, ledger: Arc<dyn LedgerWriter>) {
        *self.guard.ledger.write() = Some(ledger);
    }

    pub fn set_approval(&self, approval: Arc<dyn ApprovalChannel>) {
        *self.guard.approval.write() = Some(approval);
    }

    pub fn is_halted(&self) -> bool {
        self.halted.load(Ordering::SeqCst)
    }

    /// 急停：中断进行中调用（不可中断标待终止）、冻结会话、写 Ledger。
    pub fn halt(&self, reason: &str) -> Result<()> {
        self.halted.store(true, Ordering::SeqCst);
        let event = RawEvent::new(
            EventType::Halt,
            "*",
            pexus_types::new_id(),
            serde_json::json!({"reason": reason}),
        );
        self.commit_event(event)
    }

    pub fn resume(&self) {
        self.halted.store(false, Ordering::SeqCst);
    }

    /// 会话初始化：锁定能力快照并在 Horizon Manager 注册模式。
    pub fn init_session(&self, session: &str) -> Result<()> {
        let mode = self.config.default_mode;
        self.horizon.get_or_init(session, mode);
        self.catalog.init_session(session, self.registry.epoch().0);
        Ok(())
    }

    /// [v0.15.0 Medium] 显式刷新会话定义基线：与 init_session 使用同一
    /// epoch 权威源（registry），避免漂移后无恢复路径。
    pub fn refresh_session(&self, session: &str) -> Result<()> {
        self.catalog
            .refresh_snapshot(session, self.registry.epoch().0);
        Ok(())
    }

    pub fn close_session(&self, session: &str) {
        // [v0.13.0] 彻底清理会话目录/快照表，避免长生命周期无界增长。
        self.catalog.remove_session(session);
        self.horizon.remove_session(session);
    }

    pub fn mode(&self, session: &str) -> Mode {
        self.horizon.mode(session)
    }

    /// 模式切换。核心语义在 HorizonManager，副作用由上层执行。
    pub fn switch_mode(&self, session: &str, to: Mode, explicit_confirm: bool) -> Result<()> {
        let from = self.mode(session);
        let effects = self.horizon.switch(horizon::ModeSwitch {
            session: session.into(),
            from,
            to,
            explicit_confirm,
        })?;
        if effects.clear_ptc_expansion {
            self.catalog.shrink(session);
        }
        let event = RawEvent::new(
            EventType::ModeSwitch,
            session,
            pexus_types::new_id(),
            serde_json::json!({"from": from.as_str(), "to": to.as_str()}),
        )
        .with_mode(to);
        self.commit_event(event)?;
        self.bus.publish(BusEvent::new(
            "mode.switch",
            serde_json::json!({"from": from.as_str(), "to": to.as_str()}),
            "mode-switch",
            "mode-switch",
        ));
        Ok(())
    }

    /// 工具调用授权（不执行工具）。
    ///
    /// [v0.6.0] 拒绝事件也必须入账（MCP 审计最佳实践：记录 denied 结果）。
    /// 拒绝原因只含策略文案，不含用户参数，故可直接写账。
    pub fn authorize(&self, call: &ToolCall, ctx: &CausationContext) -> Result<Authorization> {
        match self.guard.guard(call, ctx)? {
            GuardOutcome::Allow {
                tool,
                arguments,
                event,
            } => Ok(Authorization::Ready {
                tool,
                arguments,
                event,
            }),
            GuardOutcome::GuideAutoLoaded(text) => Ok(Authorization::GuideLoaded(text)),
            GuardOutcome::Deny(reason) => {
                let mut event = RawEvent::new(
                    EventType::PolicyDenied,
                    &call.session,
                    &ctx.correlation_id,
                    serde_json::json!({
                        "outcome": "denied",
                        "status_code": 403,
                        "tool": call.name,
                        "reason": reason,
                        "caller": ctx.agent_id,
                    }),
                );
                event = event.inherit(ctx).with_mode(call.mode);
                // 拒绝事件是非高风险审计记录：Ledger 缺失时不影响拒绝本身。
                if self.guard.ledger.read().is_some() {
                    self.commit_event(event)?;
                }
                Ok(Authorization::Denied(reason))
            }
        }
    }

    /// 写账本并广播事件（由 Runtime 在工具执行前后调用）。
    pub fn commit_event(&self, event: RawEvent) -> Result<()> {
        if let Some(ledger) = self.guard.ledger.read().clone() {
            ledger.append(event.clone())?;
        } else if event.event_type.is_high_risk() {
            return Err(PexusError::Policy("高风险事件缺少 Ledger".into()));
        }
        self.bus.publish(BusEvent::new(
            format!("event.{}", event.event_type_as_str()),
            event.payload.clone(),
            &event.causation_id,
            &event.correlation_id,
        ));
        Ok(())
    }

    /// 目录变更：更新 Guard 路径映射并刷新 Guide。
    pub fn update_directories(&self, dirs: pexus_types::config::DirectoryMap) -> Result<()> {
        self.guard.set_dirs(dirs.clone());
        self.guide.on_directories_changed(&dirs)?;
        let event = RawEvent::new(
            EventType::ConfigChange,
            "*",
            pexus_types::new_id(),
            serde_json::json!({"kind": "directories"}),
        );
        self.commit_event(event)
    }
}

/// 为 RawEvent 提供字符串形式（避免依赖 serde_json::Value 的 Display）。
trait EventTypeExt {
    fn event_type_as_str(&self) -> &'static str;
}

impl EventTypeExt for RawEvent {
    fn event_type_as_str(&self) -> &'static str {
        // 事件类型全集稳定；此处用调试表示的变体名转小写 snake_case。
        match &self.event_type {
            EventType::ToolCall => "tool_call",
            EventType::PluginMount => "plugin_mount",
            EventType::SkillInvoke => "skill_invoke",
            EventType::ForgeDraft => "forge_draft",
            EventType::Approval => "approval",
            EventType::ModeSwitch => "mode_switch",
            EventType::OpaqueCall => "opaque_call",
            EventType::Redaction => "redaction",
            EventType::Tombstone => "tombstone",
            EventType::Merge => "merge",
            EventType::GuideLoad => "guide_load",
            EventType::ToolCatalogSearch => "tool_catalog_search",
            EventType::ToolEnable => "tool_enable",
            EventType::SubagentSpawn => "subagent_spawn",
            EventType::SubagentResult => "subagent_result",
            EventType::SubagentCancel => "subagent_cancel",
            EventType::AskRequest => "ask_request",
            EventType::AskResponse => "ask_response",
            EventType::ModelProbe => "model_probe",
            EventType::ModelChat => "model_chat",
            EventType::BenchmarkRun => "benchmark_run",
            EventType::BenchmarkResult => "benchmark_result",
            EventType::UnifychatImport => "unifychat_import",
            EventType::UnifychatSync => "unifychat_sync",
            EventType::RemoteConnect => "remote_connect",
            EventType::RemoteExec => "remote_exec",
            EventType::RemoteDisconnect => "remote_disconnect",
            EventType::RemoteSync => "remote_sync",
            EventType::ConfigChange => "config_change",
            EventType::PluginCrash => "plugin_crash",
            EventType::Halt => "halt",
            EventType::GuideRefresh => "guide_refresh",
            EventType::PluginUnmount => "plugin_unmount",
            EventType::PolicyDenied => "policy_denied",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> RuntimeConfig {
        RuntimeConfig::new(std::env::temp_dir().join(format!("px-core-{}", pexus_types::new_id())))
    }

    #[test]
    fn core_bootstraps_and_guide() {
        let dir = std::env::temp_dir().join(format!("px-core-{}", pexus_types::new_id()));
        let core = Core::new(RuntimeConfig::new(dir.clone())).unwrap();
        assert!(core.guide.current().is_some());
        core.init_session("s").unwrap();
        assert_eq!(core.mode("s"), Mode::Standard);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn halt_and_mode_switch() {
        let core = Core::new(cfg()).unwrap();
        core.init_session("s").unwrap();
        core.switch_mode("s", Mode::Ptc, false).unwrap();
        assert_eq!(core.mode("s"), Mode::Ptc);
        core.halt("test").unwrap();
        assert!(core.is_halted());
        core.resume();
        assert!(!core.is_halted());
    }

    #[test]
    fn high_risk_without_ledger_rejected() {
        let core = Core::new(cfg()).unwrap();
        let event = RawEvent::new(EventType::OpaqueCall, "s", "c", serde_json::json!({}));
        assert!(core.commit_event(event).is_err());
    }

    /// [v0.6.0] 拒绝事件必须入账（审计留痕）：急停后的授权拒绝应写入 PolicyDenied。
    #[test]
    fn denied_authorization_is_audited() {
        use pexus_types::tool::ToolCall;
        struct CountingLedger(
            Arc<std::sync::atomic::AtomicUsize>,
            Arc<std::sync::Mutex<Vec<EventType>>>,
        );
        impl LedgerWriter for CountingLedger {
            fn append(&self, event: RawEvent) -> pexus_types::Result<()> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.1.lock().unwrap().push(event.event_type);
                Ok(())
            }
        }
        let core = Core::new(cfg()).unwrap();
        core.init_session("s").unwrap();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let types = Arc::new(std::sync::Mutex::new(Vec::new()));
        core.set_ledger(Arc::new(CountingLedger(count.clone(), types.clone())));
        core.halt("test").unwrap(); // halt 自身会写一个 Halt 事件，先记录基线。
        let baseline = count.load(std::sync::atomic::Ordering::SeqCst);
        let call = ToolCall {
            name: "echo".into(),
            arguments: serde_json::json!({}),
            session: "s".into(),
            mode: Mode::Standard,
            correlation_id: None,
        };
        let ctx = CausationContext::root("s", Mode::Standard);
        let auth = core.authorize(&call, &ctx).unwrap();
        assert!(matches!(auth, Authorization::Denied(_)));
        assert_eq!(
            count.load(std::sync::atomic::Ordering::SeqCst),
            baseline + 1,
            "一次拒绝应追加恰好一条审计事件"
        );
        assert!(types.lock().unwrap().contains(&EventType::PolicyDenied));
    }
}
