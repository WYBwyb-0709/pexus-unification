//! # pexus-runtime
//!
//! 组装层：把 Core 与所有 Edge 模块连接成一个可运行的本地 Agent 运行时。
//! 提供内置工具、MCP RpcHandler、会话管理与端到端调用链。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use parking_lot::RwLock;
use pexus_ask::{approval_ask, AskService};
use pexus_bridge::RpcHandler;
use pexus_core::guard::{ApprovalChannel, LedgerWriter};
use pexus_core::{Authorization, Core};
use pexus_keyring::{
    credential_fingerprint, env_var_for_reference, MemoryKeyProvider, SharedKeyProvider,
};
use pexus_types::config::RuntimeConfig;
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::policy::{ApprovalRequest, ApprovalResponse};
use pexus_types::tool::{CatalogSearch, SideEffect, ToolCall, ToolDescriptor, ToolResult};
use pexus_types::{Mode, PexusError, Result};

/// 内置工具执行器。
pub type ToolExecutor = Arc<
    dyn Fn(&serde_json::Value, &CausationContext, &PexusRuntime) -> Result<serde_json::Value>
        + Send
        + Sync,
>;

/// 运行时。
pub struct PexusRuntime {
    pub config: RuntimeConfig,
    pub core: Arc<Core>,
    pub ledger: Arc<pexus_ledger::Ledger>,
    pub policy: Arc<pexus_policy::PolicyEngine>,
    pub ask: Arc<AskService>,
    pub mirror: Arc<pexus_mirror::Mirror>,
    pub compat: Arc<pexus_compat::CompatLayer>,
    pub subagents: Arc<pexus_subagent::SubagentManager>,
    pub model: Arc<pexus_model::ModelRouter>,
    pub benchmark: Arc<pexus_benchmark::BenchmarkRunner>,
    pub plugin: Arc<pexus_plugin::PluginRuntime>,
    pub forge: Arc<pexus_forge::Forge>,
    pub unifychat: Arc<pexus_unifychat::UnifyChat>,
    pub remote: Arc<pexus_remote::RemoteManager>,
    pub mesh: Arc<pexus_mesh::MeshNode>,
    pub key_provider: SharedKeyProvider,
    executors: RwLock<BTreeMap<String, ToolExecutor>>,
    sessions: RwLock<BTreeSet<String>>,
}

/// Ask → Policy 审批通道适配器。
pub struct AskApprovalChannel {
    ask: Arc<AskService>,
}

impl ApprovalChannel for AskApprovalChannel {
    fn request(&self, req: ApprovalRequest) -> Result<ApprovalResponse> {
        let mut ask = approval_ask(
            format!("批准操作: {} ({})", req.permission, req.reason),
            &req.session,
            &req.correlation_id,
            req.risk_note.clone(),
        );
        ask.timeout_ms = Some(30_000);
        let response = self.ask.ask_blocking(ask, 10)?;
        Ok(ApprovalResponse {
            id: req.id,
            approved: response.accepted,
            decided_by: "ask".into(),
            at_ms: response.at_ms,
        })
    }
}

impl PexusRuntime {
    pub fn new(config: RuntimeConfig) -> Result<Arc<Self>> {
        Self::new_with_transport(
            config,
            Arc::new(pexus_model::MockProbeTransport {
                ok: true,
                failure: None,
            }),
        )
    }

    pub fn new_with_transport(
        config: RuntimeConfig,
        transport: Arc<dyn pexus_model::ProbeTransport>,
    ) -> Result<Arc<Self>> {
        Self::new_with_backends(config, transport, None, false)
    }

    /// 生产后端：真实 russh SSH + rquickjs 隔离宿主 + OS/内存 keyring 凭证注入。
    pub fn new_production(
        config: RuntimeConfig,
        key_provider: SharedKeyProvider,
    ) -> Result<Arc<Self>> {
        Self::new_with_backends(
            config,
            Arc::new(pexus_model::MockProbeTransport {
                ok: true,
                failure: None,
            }),
            Some(key_provider),
            true,
        )
    }

    fn new_with_backends(
        config: RuntimeConfig,
        transport: Arc<dyn pexus_model::ProbeTransport>,
        key_provider: Option<SharedKeyProvider>,
        production: bool,
    ) -> Result<Arc<Self>> {
        let key_provider: SharedKeyProvider =
            key_provider.unwrap_or_else(|| Arc::new(MemoryKeyProvider::new()));
        let core = Core::new(config.clone())?;
        let ledger = pexus_ledger::Ledger::open(
            config
                .directories
                .get(pexus_types::config::DirSymbol::LedgerRoot)?,
        )?;
        let policy = Arc::new(pexus_policy::PolicyEngine::new());
        let ask = Arc::new(AskService::new());
        let mirror = Arc::new(pexus_mirror::Mirror::new());
        for mut def in pexus_mirror::builtin_definitions() {
            def.sign();
            mirror.load(def, true)?;
        }
        // 生产后端注入真实 HTTP 探测/推理，凭证只经 keyring 引用解析。
        let (transport, chat_transport): (
            Arc<dyn pexus_model::ProbeTransport>,
            Option<Arc<dyn pexus_model::ChatTransport>>,
        ) = if production {
            let resolver: pexus_model::KeyResolver = {
                let kp = key_provider.clone();
                Arc::new(move |reference: &str| kp.get(reference))
            };
            (
                Arc::new(pexus_model::HttpProbeTransport::with_key_resolver(
                    resolver.clone(),
                )),
                Some(Arc::new(pexus_model::HttpChatTransport::with_key_resolver(
                    resolver,
                ))),
            )
        } else {
            (transport, None)
        };
        let model = Arc::new(match chat_transport {
            Some(chat) => pexus_model::ModelRouter::new(transport).with_chat_transport(chat),
            None => pexus_model::ModelRouter::new(transport),
        });
        // 生产后端预载内置 provider 预设：用户按名字即可 probe/chat，
        // 无需手写端点与模型清单（凭证仍走 keyring 引用，不落明文）。
        if production {
            for preset in pexus_model::builtin_providers() {
                let _ = model.add_provider(preset);
            }
        }
        let benchmark = Arc::new(pexus_benchmark::BenchmarkRunner::new());
        let subagents = Arc::new(pexus_subagent::SubagentManager::new(
            pexus_subagent::ManagerConfig {
                max_depth: config.subagent_max_depth,
                max_concurrent: config.subagent_max_concurrent,
                ..Default::default()
            },
        ));
        let plugin = Arc::new(pexus_plugin::PluginRuntime::new(Arc::new(
            pexus_plugin::DevSigner,
        )));
        let forge = Arc::new(pexus_forge::Forge::new(plugin.clone()));
        // 聊天记录导入需跨进程持久：CLI 为一次性进程，纯内存 store 会导致"导入后查不到"。
        let unifychat_store = config
            .directories
            .get(pexus_types::config::DirSymbol::CacheRoot)
            .map(|p| p.join("unifychat.json"))
            .unwrap_or_else(|_| config.base_dir.join("unifychat.json"));
        let unifychat = Arc::new(
            pexus_unifychat::UnifyChat::with_persistence(&unifychat_store)
                .map_err(|e| PexusError::External(format!("UnifyChat 存储初始化失败: {e}")))?,
        );
        let remote: Arc<pexus_remote::RemoteManager> = if production {
            let resolver = key_provider.clone();
            let ssh =
                pexus_remote::russh_transport::RusshTransport::new(Arc::new(move |ref_: &str| {
                    if ref_.starts_with("keyring://") {
                        resolver.get(ref_)
                    } else {
                        pexus_remote::russh_transport::file_key_resolver(ref_)
                    }
                }))?;
            Arc::new(pexus_remote::RemoteManager::new(Arc::new(ssh)))
        } else {
            Arc::new(pexus_remote::RemoteManager::new(Arc::new(
                pexus_remote::MockTransport,
            )))
        };

        // 移动端消息节点：身份 nsec 落盘（0600），relay 清单从 mesh/relays.json 读取。
        // 与 UnifyChat 一样跨进程持久，CLI 一次性进程重启后 npub 保持不变。
        let mesh_dir = config
            .directories
            .get(pexus_types::config::DirSymbol::CacheRoot)
            .map(|p| p.join("mesh"))
            .unwrap_or_else(|_| config.base_dir.join("mesh"));
        let mesh_identity = pexus_mesh::MeshNode::load_or_create_identity(&mesh_dir.join("nsec"))?;
        let relays: Vec<String> = std::fs::read_to_string(mesh_dir.join("relays.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mesh = Arc::new(pexus_mesh::MeshNode::new_with_store(
            mesh_identity,
            pexus_mesh::MeshConfig {
                listen_addr: "127.0.0.1:0".into(),
                relays,
                ..Default::default()
            },
            Some(mesh_dir.join("inbox.json")),
        ));

        // 事件接收器：统一写账本。
        let sink: Arc<dyn Fn(RawEvent) + Send + Sync> = {
            let l = ledger.clone();
            Arc::new(move |event| {
                // 账本写入失败不得静默：否则事件看似发出、实际丢失。
                if let Err(e) = l.append(event) {
                    eprintln!("[pexus] 账本写入失败: {e}");
                }
            })
        };
        policy.set_event_sink(sink.clone());
        ask.set_event_sink(sink.clone());
        subagents.set_event_sink(sink.clone());
        model.set_event_sink(sink.clone());
        benchmark.set_event_sink(sink.clone());
        plugin.set_event_sink(sink.clone());
        forge.set_event_sink(sink.clone());
        unifychat.set_event_sink(sink.clone());
        remote.set_event_sink(sink.clone());

        // 兼容层：能力代理经核心工具调用。
        let proxy: pexus_compat::CapabilityProxy =
            Arc::new(|api: &str, args: &serde_json::Value| {
                Ok(serde_json::json!({"proxied": api, "args": args}))
            });
        let host: Arc<dyn pexus_compat::HostAdapter> = if production {
            let h = Arc::new(pexus_compat::quickjs_host::QuickJsHost::new(
                pexus_mirror::MirrorSource::Opencode,
                proxy.clone(),
                pexus_compat::HostLimits::default(),
            ));
            h.set_event_sink(sink.clone());
            h
        } else {
            let h = Arc::new(pexus_compat::IsolatedJsHost::new(
                pexus_mirror::MirrorSource::Opencode,
                proxy.clone(),
                pexus_compat::HostLimits::default(),
            ));
            h.set_event_sink(sink.clone());
            h
        };
        let compat = Arc::new(
            pexus_compat::CompatLayer::new(mirror.clone())
                .with_opaque_approver(Arc::new(|_, _| Ok(false))),
        );
        compat.set_event_sink(sink.clone());
        compat.register(host);

        let runtime = Arc::new(Self {
            config: config.clone(),
            core: core.clone(),
            ledger,
            policy,
            ask,
            mirror,
            compat,
            subagents,
            model,
            benchmark,
            plugin,
            forge,
            unifychat,
            remote,
            mesh,
            key_provider,
            executors: RwLock::new(BTreeMap::new()),
            sessions: RwLock::new(BTreeSet::new()),
        });

        core.set_policy(runtime.policy.clone());
        core.set_ledger(runtime.ledger.clone());
        core.set_approval(Arc::new(RejectApproval));
        runtime.install_builtin_tools()?;
        runtime.install_builtin_benchmarks();
        Ok(runtime)
    }

    /// 启用 Ask 审批通道（高风险操作将阻塞等待用户响应）。
    pub fn enable_ask_approval(self: &Arc<Self>) {
        self.core.set_approval(Arc::new(AskApprovalChannel {
            ask: self.ask.clone(),
        }));
    }

    fn install_builtin_tools(&self) -> Result<()> {
        use pexus_plugin::GenomeBuilder;
        use pexus_types::genome::{GenomeStatus, Origin, Signature};
        let builtins = [
            ("echo", vec![]),
            ("time.now", vec![]),
            ("fs.read", vec!["fs:read:${workspace_root}"]),
            ("ledger.stats", vec![]),
            ("model.list", vec![]),
            ("unifychat.status", vec![]),
            ("remote.list", vec![]),
            ("policy.list", vec![]),
            ("benchmark.list", vec![]),
        ];
        let mut ops = Vec::new();
        for (name, perms) in builtins {
            let mut g = GenomeBuilder::new(format!("pexus.tool.{name}"), "0.1.0")
                .origin(Origin::Native)
                .tool(name, format!("./schema/{name}.json"))
                .build();
            for p in perms {
                g.permissions.push(p.into());
            }
            for t in &mut g.capabilities.tools {
                t.read_only = true;
            }
            g.signature = Signature::Signed;
            g.signature_value = Some(self.plugin.sign(&g)?);
            g.status = GenomeStatus::Signed;
            ops.push(pexus_types::genome::RegistryOp::Mount { genome: g });
        }
        self.core.registry.commit(ops, Mode::Standard)?;
        self.core.catalog.rebuild(self.core.registry.list_tools());

        // 注册执行器。
        self.register_executor("echo", |args, _, _| Ok(serde_json::json!({"echo": args.get("text").cloned().unwrap_or(serde_json::Value::Null)})));
        self.register_executor("time.now", |_, _, _| {
            Ok(serde_json::json!({"now": pexus_types::now_rfc3339()}))
        });
        self.register_executor("fs.read", |args, _, rt| {
            let path = args
                .get("path")
                .and_then(|p| p.as_str())
                .ok_or_else(|| PexusError::Contract("缺少 path".into()))?;
            let full = rt.config.directories.expand(path)?;
            let content = std::fs::read_to_string(&full)
                .map_err(|e| PexusError::Io(format!("读取失败: {e}")))?;
            Ok(serde_json::json!({"path": full.to_string_lossy(), "content": content}))
        });
        self.register_executor("ledger.stats", |_, _, rt| Ok(rt.ledger.stats()));
        self.register_executor("model.list", |_, _, rt| {
            Ok(serde_json::json!({"models": rt.model.list_models()}))
        });
        self.register_executor("unifychat.status", |_, _, rt| Ok(rt.unifychat.status()));
        self.register_executor("remote.list", |_, _, rt| {
            Ok(serde_json::json!({"targets": rt.remote.targets()}))
        });
        self.register_executor("policy.list", |_, _, rt| {
            Ok(serde_json::json!({"rules": rt.policy.list()}))
        });
        self.register_executor("benchmark.list", |_, _, rt| {
            Ok(serde_json::json!({"suites": rt.benchmark.list()}))
        });
        Ok(())
    }

    fn install_builtin_benchmarks(&self) {
        use pexus_benchmark::{BenchmarkConfig, FnCase, Suite};
        for name in pexus_benchmark::BUILTIN_SUITES {
            let suite = Suite::new(*name).add(FnCase::new("baseline", |_: &BenchmarkConfig| {
                Ok(pexus_benchmark::CaseResult {
                    name: "baseline".into(),
                    latency_ms: 1.0,
                    success: true,
                    tokens: 0,
                    fps: if *name == "motion" { Some(60.0) } else { None },
                    drop_rate: if *name == "motion" { Some(0.0) } else { None },
                })
            }));
            self.benchmark.register(suite);
        }
    }

    pub fn register_executor<F>(&self, name: &str, executor: F)
    where
        F: Fn(&serde_json::Value, &CausationContext, &PexusRuntime) -> Result<serde_json::Value>
            + Send
            + Sync
            + 'static,
    {
        self.executors
            .write()
            .insert(name.to_string(), Arc::new(executor));
    }

    /// 初始化会话：加载 Guide 并锁定能力快照。
    pub fn init_session(&self, session: &str) -> Result<()> {
        self.core.init_session(session)?;
        self.core.guide.load(session, "main")?;
        self.sessions.write().insert(session.to_string());
        Ok(())
    }

    pub fn close_session(&self, session: &str) {
        self.core.close_session(session);
        self.sessions.write().remove(session);
    }

    pub fn sessions(&self) -> Vec<String> {
        self.sessions.read().iter().cloned().collect()
    }

    /// 端到端工具调用：授权 → 写账本 → 执行 → 返回结果。
    pub fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
        ctx: &CausationContext,
        mode: Mode,
    ) -> Result<ToolResult> {
        let started = std::time::Instant::now();
        // 元工具在本地处理。
        if let Some(result) = self.handle_meta(name, &arguments, ctx, mode)? {
            return Ok(result);
        }
        let call = ToolCall {
            name: name.to_string(),
            arguments,
            session: ctx.session.clone(),
            mode,
            correlation_id: Some(ctx.correlation_id.clone()),
        };
        let authorization = match self.core.authorize(&call, ctx) {
            Ok(a) => a,
            Err(e) => return Ok(ToolResult::failure(e.to_string())),
        };
        let mut event = match authorization {
            Authorization::Ready {
                event, arguments, ..
            } => {
                // Guide 已加载但授权通过后仍重试一次。
                let _ = arguments;
                event
            }
            Authorization::GuideLoaded(_) => {
                let auth2 = self.core.authorize(&call, ctx)?;
                match auth2 {
                    Authorization::Ready { event, .. } => event,
                    Authorization::GuideLoaded(_) => {
                        return Ok(ToolResult::failure("Guide 加载失败"))
                    }
                    Authorization::Denied(reason) => return Ok(ToolResult::failure(reason)),
                }
            }
            Authorization::Denied(reason) => return Ok(ToolResult::failure(reason)),
        };
        let executor = self
            .executors
            .read()
            .get(name)
            .cloned()
            .ok_or_else(|| PexusError::NotFound(format!("工具执行器未注册: {name}")))?;
        let output = executor(&event.payload["arguments"], ctx, self);
        let result = match output {
            Ok(value) => ToolResult {
                ok: true,
                content: value,
                reversible: true,
                side_effect: SideEffect::Read,
                replayable: true,
                duration_ms: started.elapsed().as_millis() as u64,
                error: None,
            },
            Err(e) => ToolResult {
                ok: false,
                content: serde_json::Value::Null,
                reversible: true,
                side_effect: SideEffect::None,
                replayable: true,
                duration_ms: started.elapsed().as_millis() as u64,
                error: Some(e.to_string()),
            },
        };
        event.payload["result"] = serde_json::to_value(&result).unwrap_or_default();
        event.payload["duration_ms"] = serde_json::json!(result.duration_ms);
        self.core.commit_event(event)?;
        Ok(result)
    }

    fn handle_meta(
        &self,
        name: &str,
        args: &serde_json::Value,
        ctx: &CausationContext,
        mode: Mode,
    ) -> Result<Option<ToolResult>> {
        match name {
            "guide.get" => {
                let text = self.core.guide.load(&ctx.session, &ctx.agent_id)?;
                Ok(Some(ToolResult::success(
                    serde_json::json!({"guide": text}),
                )))
            }
            "tool.search" => {
                let q: CatalogSearch =
                    serde_json::from_value(args.clone()).unwrap_or(CatalogSearch {
                        query: String::new(),
                        tags: vec![],
                        limit: 20,
                        include_write: false,
                    });
                let hits = self.core.catalog.search(&ctx.session, mode, &q);
                self.core.commit_event(
                    RawEvent::new(
                        EventType::ToolCatalogSearch,
                        &ctx.session,
                        &ctx.correlation_id,
                        serde_json::json!({"query": q.query, "hits": hits.len()}),
                    )
                    .inherit(ctx),
                )?;
                Ok(Some(ToolResult::success(serde_json::json!({"hits": hits}))))
            }
            "tool.describe" => {
                let target = args.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let desc = self.core.catalog.describe(&ctx.session, mode, target);
                Ok(Some(ToolResult::success(
                    serde_json::to_value(desc).unwrap_or(serde_json::Value::Null),
                )))
            }
            "tool.enable" | "tool.disable" => {
                let target = args.get("name").and_then(|n| n.as_str()).unwrap_or("");
                if name == "tool.enable" {
                    self.core.catalog.enable(&ctx.session, mode, target)?;
                } else {
                    self.core.catalog.disable(&ctx.session, mode, target)?;
                }
                self.core.commit_event(
                    RawEvent::new(
                        EventType::ToolEnable,
                        &ctx.session,
                        &ctx.correlation_id,
                        serde_json::json!({"name": target, "enabled": name == "tool.enable"}),
                    )
                    .inherit(ctx),
                )?;
                Ok(Some(ToolResult::success(
                    serde_json::json!({"name": target}),
                )))
            }
            "ask" => {
                let question = args.get("question").and_then(|q| q.as_str()).unwrap_or("");
                let mut req = pexus_types::agent::AskRequest::new(
                    question,
                    pexus_types::agent::AskKind::Clarify,
                    &ctx.session,
                    &ctx.correlation_id,
                );
                req.timeout_ms = Some(5_000);
                let resp = self.ask.ask_blocking(req, 1)?;
                Ok(Some(ToolResult::success(
                    serde_json::to_value(resp).unwrap_or_default(),
                )))
            }
            _ => Ok(None),
        }
    }

    /// 全局急停。
    pub fn halt(&self, reason: &str) -> Result<()> {
        self.core.halt(reason)?;
        let ctx = CausationContext::default();
        self.remote.halt(&ctx)?;
        Ok(())
    }

    pub fn resume(&self) {
        self.core.resume();
        self.remote.resume();
    }

    pub fn is_halted(&self) -> bool {
        self.core.is_halted()
    }
}

/// 默认审批通道：拒绝（与 Policy 缺失时一致）。
struct RejectApproval;
impl ApprovalChannel for RejectApproval {
    fn request(&self, req: ApprovalRequest) -> Result<ApprovalResponse> {
        Ok(ApprovalResponse {
            id: req.id,
            approved: false,
            decided_by: "system:default-deny".into(),
            at_ms: chrono::Utc::now().timestamp_millis(),
        })
    }
}

impl RpcHandler for PexusRuntime {
    fn list_tools(&self, mode: Mode, session: &str) -> Vec<ToolDescriptor> {
        self.core.catalog.visible_tools(session, mode)
    }
    fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
        ctx: &CausationContext,
        mode: Mode,
    ) -> Result<ToolResult> {
        if self.core.is_halted() {
            return Err(PexusError::Halted("运行时已急停".into()));
        }
        self.call_tool(name, arguments, ctx, mode)
    }
    fn guide(&self, session: &str) -> String {
        self.core
            .guide
            .load(session, "main")
            .unwrap_or_else(|_| "Guide 加载失败".into())
    }
    fn set_mode(&self, session: &str, mode: Mode, confirm: bool) -> Result<()> {
        self.core.switch_mode(session, mode, confirm)
    }
    fn current_mode(&self, session: &str) -> Mode {
        self.core.mode(session)
    }

    fn subagents_list(&self) -> Vec<serde_json::Value> {
        self.subagents
            .list()
            .iter()
            .filter_map(|h| serde_json::to_value(h).ok())
            .collect()
    }

    fn subagents_spawn(
        &self,
        spec: &pexus_types::agent::SubagentSpec,
        ctx: &CausationContext,
    ) -> Result<serde_json::Value> {
        // 父权限为空：子 agent 不得获得任何超出调用者的能力。
        let handle = self.subagents.spawn(spec.clone(), ctx, &[])?;
        serde_json::to_value(handle).map_err(|e| PexusError::Serialization(e.to_string()))
    }

    fn unifychat_status(&self) -> serde_json::Value {
        self.unifychat.status()
    }

    fn unifychat_sync(&self, source: &str) -> Result<serde_json::Value> {
        let source = pexus_types::external::ChatSource::parse(source)
            .ok_or_else(|| PexusError::Config(format!("未知聊天来源: {source}")))?;
        let watermark = self.unifychat.sync(source, None)?;
        serde_json::to_value(watermark).map_err(|e| PexusError::Serialization(e.to_string()))
    }

    fn model_providers(&self) -> serde_json::Value {
        serde_json::json!({
            "providers": self.model.providers(),
            "models": self.model.list_models(),
            "default": self.model.default_model(),
            "allowed": self.model.allowed(),
        })
    }

    fn auth_status(&self) -> serde_json::Value {
        // 只暴露来源与脱敏指纹，绝不返回明文凭证。
        let providers: Vec<serde_json::Value> = self
            .model
            .providers()
            .iter()
            .map(|p| {
                let reference = p.api_key_ref.clone().unwrap_or_default();
                let env_var = env_var_for_reference(&reference);
                // 用精确来源判定：分层提供者会区分 keyring / environment / missing，
                // 避免把「环境变量回退命中」误报为 keyring。
                let source = if reference.is_empty() {
                    pexus_keyring::CredentialSource::Missing
                } else {
                    self.key_provider.credential_source(&reference)
                };
                let configured = source != pexus_keyring::CredentialSource::Missing;
                // 指纹只对已配置的来源计算，避免泄露任何明文。
                let fingerprint = if configured {
                    self.key_provider
                        .get(&reference)
                        .ok()
                        .map(|s| credential_fingerprint(&s))
                } else {
                    None
                };
                serde_json::json!({
                    "id": p.id,
                    "key_ref": reference,
                    "env_var": env_var,
                    "source": source.as_str(),
                    "configured": configured,
                    "fingerprint": fingerprint,
                })
            })
            .collect();
        serde_json::json!({"providers": providers})
    }

    fn system_status(&self) -> serde_json::Value {
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "halted": self.is_halted(),
            "sessions": self.sessions(),
            "ledger": self.ledger.stats(),
            "tools": self.core.catalog.visible_tools("ui", Mode::Standard).len(),
            "unifychat": self.unifychat.status(),
            "mesh": self.mesh.status(),
        })
    }

    fn mesh_status(&self) -> serde_json::Value {
        self.mesh.status()
    }

    fn mesh_identity(&self) -> serde_json::Value {
        serde_json::json!({
            "npub": self.mesh.npub(),
            "public_hex": self.mesh.identity().public_hex(),
            "relays": self.mesh.relay_urls(),
        })
    }

    fn mesh_messages(&self, peer: Option<&str>) -> Vec<serde_json::Value> {
        self.mesh
            .messages(peer)
            .iter()
            .map(|m| serde_json::to_value(m).unwrap_or_default())
            .collect()
    }

    fn mesh_send(
        &self,
        to: &str,
        text: &str,
        peer_addr: Option<&str>,
    ) -> pexus_types::Result<serde_json::Value> {
        // RPC 是同步的，mesh.send 是异步的：在独立线程上建 current-thread runtime 执行，
        // 避免在调用方的 runtime 里嵌套 block_on 造成 panic。
        let mesh = self.mesh.clone();
        let to = to.to_string();
        let text = text.to_string();
        let addr = peer_addr.map(|s| s.to_string());
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| pexus_types::PexusError::Io(format!("mesh runtime 构建失败: {e}")))?;
            rt.block_on(mesh.send(&to, &text, addr.as_deref()))
        });
        match handle.join() {
            Ok(Ok(report)) => serde_json::to_value(report)
                .map_err(|e| pexus_types::PexusError::Config(format!("结果序列化失败: {e}"))),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(pexus_types::PexusError::Io("mesh 发送线程崩溃".into())),
        }
    }

    fn mesh_flush(&self) -> pexus_types::Result<usize> {
        let mesh = self.mesh.clone();
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| pexus_types::PexusError::Io(format!("mesh runtime 构建失败: {e}")))?;
            Ok(rt.block_on(mesh.flush_pending()))
        });
        match handle.join() {
            Ok(Ok(n)) => Ok(n),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(pexus_types::PexusError::Io("mesh flush 线程崩溃".into())),
        }
    }

    fn mesh_add_relay(&self, url: &str) -> pexus_types::Result<()> {
        if !(url.starts_with("ws://") || url.starts_with("wss://")) {
            return Err(pexus_types::PexusError::Config(
                "relay 必须以 ws:// 或 wss:// 开头".into(),
            ));
        }
        self.mesh.add_relay(url.to_string());
        // 持久化 relay 清单。
        let mesh_dir = self
            .config
            .directories
            .get(pexus_types::config::DirSymbol::CacheRoot)
            .map(|p| p.join("mesh"))
            .unwrap_or_else(|_| self.config.base_dir.join("mesh"));
        let _ = std::fs::create_dir_all(&mesh_dir);
        let _ = std::fs::write(
            mesh_dir.join("relays.json"),
            serde_json::to_string_pretty(&self.mesh.relay_urls()).unwrap_or_default(),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> RuntimeConfig {
        RuntimeConfig::new(
            std::env::temp_dir().join(format!("px-runtime-{}", pexus_types::new_id())),
        )
    }

    #[test]
    fn end_to_end_tool_call() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("s1").unwrap();
        let ctx = CausationContext::root("s1", Mode::Standard);
        let result = rt
            .call_tool(
                "echo",
                serde_json::json!({"text": "hello"}),
                &ctx,
                Mode::Standard,
            )
            .unwrap();
        assert!(result.ok);
        assert_eq!(result.content["echo"], "hello");
        let ledger = rt.ledger.query(&pexus_types::events::CausalQuery {
            session: Some("s1".into()),
            ..Default::default()
        });
        assert!(!ledger.is_empty());
    }

    #[test]
    fn ptc_progressive_flow() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("s1").unwrap();
        rt.core.switch_mode("s1", Mode::Ptc, false).unwrap();
        let ctx = CausationContext::root("s1", Mode::Ptc);
        // PTC 下普通工具不可见
        let r = rt
            .call_tool("echo", serde_json::json!({"text":"x"}), &ctx, Mode::Ptc)
            .unwrap();
        assert!(!r.ok);
        // 搜索并展开
        let r = rt
            .call_tool(
                "tool.search",
                serde_json::json!({"query":"echo"}),
                &ctx,
                Mode::Ptc,
            )
            .unwrap();
        assert!(r.ok);
        rt.call_tool(
            "tool.enable",
            serde_json::json!({"name":"echo"}),
            &ctx,
            Mode::Ptc,
        )
        .unwrap();
        let r = rt
            .call_tool("echo", serde_json::json!({"text":"ok"}), &ctx, Mode::Ptc)
            .unwrap();
        assert!(r.ok);
    }

    #[test]
    fn halt_blocks_calls() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("s1").unwrap();
        rt.halt("test").unwrap();
        assert!(rt.is_halted());
        let ctx = CausationContext::root("s1", Mode::Standard);
        let r = rt
            .call_tool(
                "echo",
                serde_json::json!({"text":"x"}),
                &ctx,
                Mode::Standard,
            )
            .unwrap();
        assert!(!r.ok);
    }

    #[test]
    fn production_backends_are_wired() {
        let provider: SharedKeyProvider = Arc::new(MemoryKeyProvider::new());
        provider
            .set("keyring://pexus/deepseek", "test-key")
            .unwrap();
        let rt = PexusRuntime::new_production(cfg(), provider.clone()).unwrap();
        assert!(rt
            .compat
            .adapter(pexus_mirror::MirrorSource::Opencode)
            .is_some());
        assert_eq!(
            rt.key_provider.get("keyring://pexus/deepseek").unwrap(),
            "test-key"
        );
        // 生产宿主使用真实 QuickJS：加载插件后 invoke 走能力代理。
        let host = rt
            .compat
            .adapter(pexus_mirror::MirrorSource::Opencode)
            .unwrap();
        host.load(
            "rt-js",
            "export default { invoke(api, args) { return pexus.call(api, args); } };",
        )
        .unwrap();
        let out = host
            .invoke("rt-js", "ctx.inject", &serde_json::json!({"x": 1}))
            .unwrap();
        assert_eq!(out["proxied"], "ctx.inject");
    }
}
