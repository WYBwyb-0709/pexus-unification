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
    /// [v0.14.0 Medium] mesh（P2P/Nostr）后台启动失败标记：
    /// 旧实现仅 eprintln 仍返回 Ok(runtime)，上层误以为全功能正常。
    mesh_degraded: std::sync::atomic::AtomicBool,
    /// [v0.17.0 Medium] mesh 后台线程的关闭信号：`Drop` 时唤醒，
    /// 线程退出 block_on → 专属 tokio runtime 与监听/订阅任务随之释放。
    /// 旧实现用 `future::pending()` 永久保活且无任何 shutdown 通道，
    /// 每次构造 runtime 都泄漏一个线程 + 端口 + relay 连接。
    mesh_shutdown: Arc<tokio::sync::Notify>,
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

/// [v0.17.0 Medium] runtime 释放时通知 mesh 线程退出（见 mesh_shutdown 说明）。
impl Drop for PexusRuntime {
    fn drop(&mut self) {
        self.mesh_shutdown.notify_one();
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
            mesh: mesh.clone(),
            key_provider,
            executors: RwLock::new(BTreeMap::new()),
            sessions: RwLock::new(BTreeSet::new()),
            mesh_degraded: std::sync::atomic::AtomicBool::new(false),
            mesh_shutdown: Arc::new(tokio::sync::Notify::new()),
        });

        core.set_policy(runtime.policy.clone());
        core.set_ledger(runtime.ledger.clone());
        core.set_approval(Arc::new(RejectApproval));
        runtime.install_builtin_tools()?;
        runtime.install_builtin_benchmarks();
        // 移动端走 mcp http/stdio，运行时是同步构造的；在专属线程上常驻一个
        // tokio runtime 启动 mesh，使 P2P 监听与 Nostr 订阅真正在后台运行。
        // 独立线程也避免在调用方已有 runtime 时嵌套 block_on 触发 panic。
        let (mesh_started_tx, mesh_started_rx) = std::sync::mpsc::channel();
        let mesh_for_start = mesh.clone();
        let mesh_shutdown = runtime.mesh_shutdown.clone();
        let spawned = std::thread::Builder::new()
            .name("pexus-mesh".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = mesh_started_tx.send(Err(format!("runtime 构建失败: {e}")));
                        return;
                    }
                };
                rt.block_on(async move {
                    if let Err(e) = mesh_for_start.start().await {
                        let _ = mesh_started_tx.send(Err(e.to_string()));
                        return;
                    }
                    let _ = mesh_started_tx.send(Ok(()));
                    // 保持 runtime 存活，后台 accept / 订阅任务才能持续运行；
                    // 收到关闭信号（runtime Drop）后退出，避免线程/端口永久泄漏。
                    tokio::select! {
                        _ = std::future::pending::<()>() => {}
                        _ = mesh_shutdown.notified() => {}
                    }
                });
            });
        match spawned {
            Ok(_) => match mesh_started_rx.recv() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    eprintln!("[pexus] mesh 启动失败: {e}");
                    runtime
                        .mesh_degraded
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                Err(_) => {
                    eprintln!("[pexus] mesh 启动线程提前退出");
                    runtime
                        .mesh_degraded
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
            },
            Err(e) => {
                eprintln!("[pexus] mesh 启动线程创建失败: {e}");
                runtime
                    .mesh_degraded
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }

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
            let full = resolve_workspace_path(rt, path)?;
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

    /// [v0.15.0 Medium] 显式刷新会话定义基线（重新审批语义）。
    /// 此前 refresh_snapshot 仅存在于内部方法，定义漂移后无恢复路径。
    pub fn refresh_session(&self, session: &str) -> Result<()> {
        self.core.refresh_session(session)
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
        // [v0.15.0 High] 执行器 panic 未捕获会穿透 handle() 杀死整个 stdio
        // 服务，且本 correlation 在账本零痕迹。catch_unwind 转为失败结果并落账。
        let output = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            executor(&event.payload["arguments"], ctx, self)
        }))
        .unwrap_or_else(|payload| {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown".into()
            };
            Err(PexusError::Contract(format!("工具执行器 panic: {msg}")))
        });
        let mut result = match output {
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
        // [v0.6.0 High] 账本脱敏：执行已完成（用的是原始参数与原始结果），
        // 落盘前把 arguments/result 替换为「键名 + 类型 + 12 位短哈希」摘要，
        // 杜绝密钥、PII、文件内容明文进入不可篡改账本；保留可审计的变更指纹。
        event.payload["arguments"] =
            pexus_types::events::ledger_safe_view(&event.payload["arguments"]);
        event.payload["result"] = pexus_types::events::ledger_safe_view(&event.payload["result"]);
        // [v0.15.0 High] commit 失败时工具已执行（副作用已发生）：
        // 不得整体返回 Err——客户端按失败重试会重复副作用。
        // 结果照常返回并标注审计降级，由运维通过日志/账本告警补救。
        if let Err(e) = self.core.commit_event(event) {
            eprintln!("[pexus-runtime] 账本提交失败（审计降级）: {e}");
            result.error = Some(format!("工具已执行，但账本审计降级: {e}"));
        }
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

    /// 全局急停。[v0.14.0 High] 两个阶段都必须执行：旧实现 core.halt 写账本
    /// 失败（? 提前返回）会跳过 remote.halt，导致远端 SSH 未断却上报成功。
    /// 现在两阶段都执行并聚合错误，确保急停副作用完整。
    pub fn halt(&self, reason: &str) -> Result<()> {
        let ctx = CausationContext::default();
        let core_result = self.core.halt(reason);
        // 无论账本写入是否成功，都必须断开所有远端会话。
        let remote_result = self.remote.halt(&ctx);
        match (core_result, remote_result) {
            (Ok(()), Ok(_)) => Ok(()),
            (Err(e), Ok(_)) => Err(e),
            (Ok(()), Err(e)) => Err(e),
            (Err(core_err), Err(remote_err)) => Err(PexusError::Contract(format!(
                "急停部分失败: 账本={core_err}; 远端={remote_err}"
            ))),
        }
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

/// 把工具实参路径限制在 workspace_root 内。
///
/// `DirectoryMap::expand` 只做字符串替换，`../`、绝对路径与符号链接都会逃逸。
/// 这里解析真实路径（`canonicalize` 会解开符号链接）后按路径分量比较前缀；
/// 目标尚不存在时用已解析的父目录拼接文件名再校验。
fn resolve_workspace_path(rt: &PexusRuntime, path: &str) -> Result<std::path::PathBuf> {
    let expanded = rt.config.directories.expand(path)?;
    let root = rt
        .config
        .directories
        .get(pexus_types::config::DirSymbol::WorkspaceRoot)?;
    let root = std::fs::canonicalize(root)
        .map_err(|e| PexusError::Policy(format!("工作区根目录不可解析: {e}")))?;
    let resolved = match std::fs::canonicalize(&expanded) {
        Ok(p) => p,
        Err(_) => {
            let parent = expanded
                .parent()
                .ok_or_else(|| PexusError::Policy(format!("无效路径: {path}")))?;
            let parent = std::fs::canonicalize(parent)
                .map_err(|_| PexusError::Policy(format!("路径不存在或父目录不可解析: {path}")))?;
            let name = expanded
                .file_name()
                .ok_or_else(|| PexusError::Policy(format!("无效路径: {path}")))?;
            parent.join(name)
        }
    };
    if !resolved.starts_with(&root) {
        return Err(PexusError::Policy(format!("路径越出工作区: {path}")));
    }
    Ok(resolved)
}

impl RpcHandler for PexusRuntime {
    fn list_tools(&self, mode: Mode, session: &str) -> Vec<ToolDescriptor> {
        self.core.catalog.visible_tools(session, mode)
    }
    fn definitions_hash(&self) -> String {
        self.core.catalog.current_definition_hash()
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
    fn halt(&self, reason: &str) -> serde_json::Value {
        // 走运行时全局急停（内部调用 core.halt + remote.halt），
        // 使 RPC 层的 call_tool 与 system/status 看到一致的 halted 状态。
        match PexusRuntime::halt(self, reason) {
            Ok(()) => serde_json::json!({"ok": true}),
            Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}),
        }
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

    fn refresh_session(&self, session: &str) -> Result<()> {
        PexusRuntime::refresh_session(self, session)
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
            // [v0.14.0] 后台启动失败不再静默：上层可据 degraded 显示降级提示。
            "mesh_degraded": self.mesh_degraded.load(std::sync::atomic::Ordering::SeqCst),
        })
    }

    fn ledger_query(
        &self,
        session: &str,
        correlation: Option<&str>,
        limit: usize,
    ) -> Vec<serde_json::Value> {
        let q = pexus_types::events::CausalQuery {
            session: Some(session.to_string()),
            correlation_id: correlation.map(|s| s.to_string()),
            limit,
            ..Default::default()
        };
        self.ledger
            .query(&q)
            .into_iter()
            .map(|n| serde_json::to_value(&n).unwrap_or_default())
            .collect()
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

    /// [v0.14.0 High] halt 两阶段：core.halt 写账本失败（? 提前返回）会
    /// 跳过 remote.halt，导致远端 SSH 未断却可能上报成功。
    /// 原因含 `sk-` 会触发账本 assert_no_secrets 拒写。
    #[test]
    fn halt_still_disconnects_remote_when_ledger_write_fails() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        // 先建立一条远端连接（MockTransport 下 ensure_connected 记录连接）。
        let target = pexus_types::external::RemoteTarget {
            id: "halt-test".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth_method: "key".into(),
            key_ref: Some("keyring://x".into()),
            known_hosts: String::new(),
            strict_host_key: false,
            allowed_commands: vec!["ls".into()],
            allow_agent_forwarding: false,
            allow_port_forwarding: false,
            workspace_root: "/w".into(),
            sync_ledger: false,
        };
        rt.remote.add_target(target).unwrap();
        let ctx = CausationContext::default();
        rt.remote.exec("halt-test", "ls", None, 1000, &ctx).unwrap();
        // 账本写入被拒（reason 含 sk-），但 remote.halt 仍须执行并报告错误。
        let result = rt.halt("sk-secret-should-be-redacted");
        assert!(result.is_err(), "账本写入失败必须反映给调用方");
        assert!(
            rt.remote.halt(&ctx).unwrap() == 0,
            "remote.halt 应已先执行断开"
        );
    }

    /// [v0.15.0 High] 执行器 panic 未捕获：stdio 服务被杀死且账本零痕迹。
    /// 修复：catch_unwind 包裹，panic 转失败 ToolResult 并照常落账。
    #[test]
    fn executor_panic_is_contained_and_recorded() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("s1").unwrap();
        // "echo" 是内置可见工具；覆盖其执行器为 panic。
        rt.register_executor("echo", |_, _, _| panic!("boom!"));
        let ctx = CausationContext::root("s1", Mode::Standard);
        let r = rt
            .call_tool(
                "echo",
                serde_json::json!({"text": "x"}),
                &ctx,
                Mode::Standard,
            )
            .expect("panic 必须被捕获，不得穿透到调用方");
        assert!(!r.ok);
        assert!(r.error.as_deref().unwrap_or("").contains("panic"));
        // 账本仍记录 ToolCall 事件（数据链完整）。
        let nodes = rt.ledger.query(&pexus_types::events::CausalQuery {
            session: Some("s1".into()),
            ..Default::default()
        });
        assert_eq!(nodes.len(), 1, "panic 事件必须入账");
    }

    /// [v0.15.0 High] commit 失败（参数键含敏感词触发 assert_no_secrets）时
    /// 工具已执行、副作用已发生：把结果整体丢弃会让客户端按失败重试，
    /// 造成重复副作用，且本次执行永久不入账。
    /// 修复：结果仍返回调用方并标注审计降级。
    #[test]
    fn commit_failure_still_returns_tool_result() {
        let config = cfg();
        let ledger_root = config
            .directories
            .get(pexus_types::config::DirSymbol::LedgerRoot)
            .unwrap()
            .to_path_buf();
        let rt = PexusRuntime::new(config).unwrap();
        rt.init_session("s1").unwrap();
        rt.register_executor("echo", |args, _, _| Ok(args.clone()));
        // 让账本 append 失败：移除账本根目录（FileLock/File::open 均失败）。
        std::fs::remove_dir_all(&ledger_root).unwrap();
        let ctx = CausationContext::root("s1", Mode::Standard);
        let r = rt
            .call_tool(
                "echo",
                serde_json::json!({"text": "abc"}),
                &ctx,
                Mode::Standard,
            )
            .expect("已执行的结果不得因账本失败而丢弃");
        assert!(r.ok);
        assert!(
            r.error.as_deref().unwrap_or("").contains("审计"),
            "须标注审计降级"
        );
    }

    /// [v0.15.0 Medium] drift 后无恢复入口：refresh_snapshot 无任何 RPC/运行时
    /// 路径可达，旧会话工具调用永久失败。修复：暴露 refresh_session。
    #[test]
    fn session_refresh_recovers_from_definition_drift() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("s1").unwrap();
        assert!(rt.core.catalog.verify_definitions("s1").is_ok());
        // 定义变更 → drift。
        rt.core.catalog.rebuild(vec![test_tool("t1")]);
        assert!(
            rt.core.catalog.verify_definitions("s1").is_err(),
            "定义变更必须触发 drift 拒绝"
        );
        // 显式刷新（重新审批语义）→ 恢复。
        rt.refresh_session("s1").unwrap();
        assert!(rt.core.catalog.verify_definitions("s1").is_ok());
    }

    fn test_tool(name: &str) -> pexus_types::tool::ToolDescriptor {
        use pexus_types::tool::{Reversibility, SideEffect, ToolSchema};
        use pexus_types::Permission;
        pexus_types::tool::ToolDescriptor {
            name: name.into(),
            plugin: "p".into(),
            schema: ToolSchema {
                name: name.into(),
                description: format!("about {name}"),
                parameters: serde_json::json!({}),
                required: vec![],
                when_to_use: None,
                examples: vec![],
                side_effect_hint: None,
                source: None,
            },
            permissions: vec![Permission::new("fs:read:/w").unwrap()],
            side_effect: SideEffect::Read,
            reversibility: Reversibility::Full,
            tags: vec![name.into()],
            enabled: true,
            core: false,
        }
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

    /// [v0.4.0] 可验证溯源：ledger/query 通过 RPC 返回带 correlation/causation 的事件，
    /// UI 可据此展示调用链，降低「48% 只在能验证时信任」的验证成本。
    #[test]
    fn ledger_query_via_rpc_exposes_causation() {
        use pexus_bridge::RpcHandler;
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("trace").unwrap();
        let ctx = CausationContext::root("trace", Mode::Standard);
        rt.call_tool(
            "echo",
            serde_json::json!({"text":"trace"}),
            &ctx,
            Mode::Standard,
        )
        .unwrap();
        let events = rt.ledger_query("trace", None, 20);
        assert!(!events.is_empty(), "账本应有事件");
        let e = &events[0];
        assert!(e.get("causation_id").is_some(), "事件应带 causation_id");
        assert!(e.get("correlation_id").is_some(), "事件应带 correlation_id");
        assert!(e.get("event_id").is_some(), "事件应带 event_id");
        // 按 correlation 过滤应能精确回放单条因果链。
        let corr = e["correlation_id"].as_str().unwrap();
        let filtered = rt.ledger_query("trace", Some(corr), 20);
        assert!(!filtered.is_empty());
        assert!(filtered.iter().all(|x| x["correlation_id"] == corr));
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

    /// 回归 [High] fs.read 路径逃逸：绝对路径与 ../ 突破 workspace_root 必须被拒绝。
    #[test]
    fn fs_read_rejects_path_escape() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("s").unwrap();
        let ctx = CausationContext::root("s", Mode::Standard);
        for path in [
            "/etc/passwd".to_string(),
            "${workspace_root}/../../escape.txt".to_string(),
        ] {
            let r = rt
                .call_tool(
                    "fs.read",
                    serde_json::json!({"path": path}),
                    &ctx,
                    Mode::Standard,
                )
                .unwrap();
            assert!(!r.ok, "越界路径不应读取成功: {path}");
            assert!(
                r.error.unwrap_or_default().contains("策略"),
                "越界路径应返回策略拒绝"
            );
        }
    }

    #[test]
    fn fs_read_allows_workspace_file() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("s").unwrap();
        let root = rt
            .config
            .directories
            .get(pexus_types::config::DirSymbol::WorkspaceRoot)
            .unwrap();
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("ok.txt"), "workspace-content").unwrap();
        let ctx = CausationContext::root("s", Mode::Standard);
        let r = rt
            .call_tool(
                "fs.read",
                serde_json::json!({"path": "${workspace_root}/ok.txt"}),
                &ctx,
                Mode::Standard,
            )
            .unwrap();
        assert!(r.ok, "workspace 内文件应可读: {:?}", r.error);
        assert_eq!(r.content["content"], "workspace-content");
    }

    /// 回归 [P0]：移动端 mcp http 入口的 mesh 节点必须自动进入 P2P 监听。
    #[test]
    fn mesh_starts_with_runtime() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        let mut addr = String::new();
        for _ in 0..50 {
            addr = rt.mesh.listen_addr();
            if !addr.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!addr.is_empty(), "构造后 mesh 应有 P2P 监听地址");
    }

    /// 回归 [High]：RPC 收到 pexus/halt 后运行时必须真正急停，
    /// 后续 tools/call 拒绝执行，system/status 报告 halted:true。
    #[test]
    fn rpc_halt_links_runtime_state() {
        let rt = PexusRuntime::new(cfg()).unwrap();
        rt.init_session("s").unwrap();
        let bridge = pexus_bridge::Bridge::new(rt.clone(), None);
        let halted = bridge.handle(&serde_json::json!({
            "jsonrpc":"2.0","id":1,"method":"pexus/halt","params":{"reason":"rpc"}
        }));
        assert_eq!(halted["result"]["halted"], true);
        assert!(rt.is_halted(), "RPC halt 必须联动 runtime 核心");
        let ctx = CausationContext::root("s", Mode::Standard);
        let call = RpcHandler::call_tool(
            &*rt,
            "echo",
            serde_json::json!({"text":"x"}),
            &ctx,
            Mode::Standard,
        );
        assert!(call.is_err(), "急停后 tools/call 必须被拒绝");
        let status =
            bridge.handle(&serde_json::json!({"jsonrpc":"2.0","id":2,"method":"system/status"}));
        assert_eq!(status["result"]["halted"], true);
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
