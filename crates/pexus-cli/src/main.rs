//! Pexus Unification CLI。

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use pexus_bridge::Bridge;
use pexus_runtime::PexusRuntime;
use pexus_types::config::RuntimeConfig;
use pexus_types::events::{CausalQuery, CausationContext};
use pexus_types::external::ChatSource;
use pexus_types::Mode;

#[derive(Parser)]
#[command(name = "pexus", version, about = "Pexus Unification 本地 Agent 运行时")]
struct Cli {
    /// 运行时数据目录
    #[arg(long, default_value = "./.pexus")]
    home: PathBuf,
    /// Agent 友好输出：所有信息型命令输出稳定 JSON 信封（{ok,data}），便于程序解析。
    /// 基于调研「CLI for Agents: provide --output json on all commands」。
    #[arg(long = "output-json", visible_alias = "json", global = true)]
    output_json: bool,
    #[command(subcommand)]
    command: Commands,
}

/// 统一 JSON 输出信封：agent 可稳定解析，成功/失败结构一致。
fn json_envelope(ok: bool, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"ok": ok, "data": data})
}

/// 信息型命令输出：json 模式输出紧凑信封；否则保持人类可读文本（默认 pretty JSON）。
fn emit_info(
    json_mode: bool,
    data: &serde_json::Value,
    human: impl FnOnce(&serde_json::Value) -> String,
) {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string(&json_envelope(true, data.clone())).unwrap()
        );
    } else {
        println!("{}", human(data));
    }
}

#[derive(Subcommand)]
enum Commands {
    /// 状态总览
    Status,
    /// 启动系统托盘（急停 / Ask 响应入口；无图形会话时降级）
    Tray,
    /// 启动原生渲染降级视图（egui，非主路径）
    Native,
    /// 调用工具
    Call {
        name: String,
        #[arg(long, default_value = "{}")]
        args: String,
        #[arg(long, default_value = "cli")]
        session: String,
        #[arg(long, default_value = "standard")]
        mode: String,
    },
    /// 列出可见工具
    Tools {
        #[arg(long, default_value = "cli")]
        session: String,
        #[arg(long, default_value = "standard")]
        mode: String,
    },
    /// 查看 Guide
    Guide {
        #[arg(long, default_value = "cli")]
        session: String,
    },
    /// 模式切换
    Mode {
        #[arg(long, default_value = "cli")]
        session: String,
        #[arg(long)]
        set: Option<String>,
    },
    /// 因果账本
    Ledger {
        #[command(subcommand)]
        action: LedgerAction,
    },
    /// 策略管理
    Policy {
        #[command(subcommand)]
        action: PolicyAction,
    },
    /// 模型接入
    Model {
        #[command(subcommand)]
        action: ModelAction,
    },
    /// API 凭证配置（一条命令完成：写入 keyring → 探测 → 设为默认）
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// 基准测试
    Benchmark {
        #[command(subcommand)]
        action: BenchmarkAction,
    },
    /// 聊天记录导入
    Unifychat {
        #[command(subcommand)]
        action: UnifychatAction,
    },
    /// 远端 SSH
    Remote {
        #[command(subcommand)]
        action: RemoteAction,
    },
    /// 反身扩展（创造模式）
    Forge {
        #[command(subcommand)]
        action: ForgeAction,
    },
    /// MCP 服务
    Mcp {
        #[command(subcommand)]
        transport: McpTransport,
    },
    /// 移动端消息（P2P 优先，Nostr relay 备用）
    Mesh {
        #[command(subcommand)]
        action: MeshAction,
    },
    /// 急停
    Halt { reason: Option<String> },
}

#[derive(Subcommand)]
enum MeshAction {
    /// 显示本节点身份（npub）
    Identity,
    /// 节点状态与通道统计
    Status,
    /// 查看会话列表
    Conversations,
    /// 查看消息（可选按对方公钥过滤）
    Messages {
        #[arg(long)]
        peer: Option<String>,
    },
    /// 发送消息（P2P 地址可选；不可达自动经 relay）
    Send {
        /// 对方的 npub 或压缩公钥 hex
        to: String,
        /// 消息正文
        text: String,
        /// 对方 P2P 地址 host:port（可选）
        #[arg(long)]
        peer_addr: Option<String>,
    },
    /// 重试离线队列（通道恢复后补发）
    Flush,
    /// 添加 Nostr relay（ws:// 或 wss://）
    AddRelay { url: String },
    /// 启动 P2P 监听（常驻，供其他节点直连）
    Serve {
        #[arg(long, default_value = "127.0.0.1:9750")]
        addr: String,
    },
}

#[derive(Subcommand)]
enum LedgerAction {
    Query {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        correlation: Option<String>,
        #[arg(long, default_value = "50")]
        limit: usize,
    },
    Stats,
}

#[derive(Subcommand)]
enum PolicyAction {
    List,
    Revoke { id: String },
}

#[derive(Subcommand)]
enum ModelAction {
    List,
    Probe { provider: String, model: String },
    SetDefault { provider: String, model: String },
    Allow { reference: String },
}

#[derive(Subcommand)]
enum AuthAction {
    /// 列出内置 provider 及其凭证状态（来源 + 脱敏指纹，无明文）
    List,
    /// 一条命令配置 provider：写入 keyring → 探测 → 设为默认 → 加白名单
    Setup {
        /// provider id（agnes / pollinations / deepseek），省略则列出可选
        provider: String,
        /// 直接给 key（不推荐：会出现在 shell 历史与 ps 输出中；请用 --stdin）
        #[arg(long, conflicts_with = "stdin")]
        key: Option<String>,
        /// 从标准输入读取 key（推荐：不进 shell 历史）
        #[arg(long)]
        stdin: bool,
        /// 指定模型（默认取该 provider 的第一个预设模型）
        #[arg(long)]
        model: Option<String>,
        /// 仅写入凭证，不探测、不设为默认（离线/CI 场景）
        #[arg(long)]
        no_probe: bool,
    },
    /// 删除某 provider 的凭证
    Remove { provider: String },
    /// 打印某 provider 的环境变量设置示例（keyring 不可用时走此路）
    Env { provider: Option<String> },
}

#[derive(Subcommand)]
enum BenchmarkAction {
    List,
    Run { suite: String },
    Compare { suite: String },
    Export { suite: String },
}

#[derive(Subcommand)]
enum UnifychatAction {
    Detect {
        path: PathBuf,
    },
    /// 导入聊天记录。默认只预览；加 --yes 才真正写入。
    Import {
        source: String,
        path: PathBuf,
        /// 仅预览，不写入（默认行为已是预览，此参数用于显式表达）
        #[arg(long)]
        dry_run: bool,
        /// 确认导入（跳过交互，适合脚本）
        #[arg(long)]
        yes: bool,
        /// 预览时记录的文件内容哈希；提供则在写入前校验文件未被替换（防 TOCTOU）
        #[arg(long)]
        expect_hash: Option<String>,
    },
    Sync {
        source: String,
    },
    Status,
}

#[derive(Subcommand)]
enum RemoteAction {
    List,
    Exec { target: String, command: String },
    Disconnect { target: String },
}

#[derive(Subcommand)]
enum ForgeAction {
    Draft { intent: String },
    Test { id: String },
    Present { id: String },
    Install { id: String },
}

#[derive(Subcommand)]
enum McpTransport {
    Stdio,
    Http {
        #[arg(long, default_value = "8787")]
        port: u16,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> pexus_types::Result<()> {
    let cli = Cli::parse();
    let config = RuntimeConfig::new(cli.home);
    // CLI 统一用生产后端 + 分层凭证（keyring 优先、环境变量兜底），
    // 这样 model probe/chat 走真实网络，且用户设置的 key 能被实际读取。
    let key_provider: pexus_keyring::SharedKeyProvider =
        Arc::new(pexus_keyring::LayeredKeyProvider::new());
    let rt = PexusRuntime::new_production(config, key_provider)?;
    let output_json = cli.output_json;

    match cli.command {
        Commands::Tray => {
            let rt_for_tray = rt.clone();
            let handle = pexus_desktop::spawn_tray(Arc::new(move |action| match action {
                pexus_desktop::TrayAction::Halt => {
                    let _ = rt_for_tray.halt("tray");
                }
                pexus_desktop::TrayAction::ShowStatus => {
                    eprintln!("[pexus] 托盘状态: halted={}", rt_for_tray.is_halted());
                }
                _ => {}
            }))?;
            println!("系统托盘已启动（退出请从托盘菜单选择）");
            let _ = handle.join();
        }
        Commands::Native => {
            let rt_for_ui = rt.clone();
            let app = pexus_desktop::NativeApp::new(Arc::new(move |action| match action {
                pexus_desktop::NativeAction::Halt => {
                    let _ = rt_for_ui.halt("native-ui");
                }
                pexus_desktop::NativeAction::SetMode(mode) => {
                    let _ = rt_for_ui.core.switch_mode("cli", mode, true);
                }
                pexus_desktop::NativeAction::AnswerAsk { .. } => {}
            }));
            pexus_desktop::run_native(app)
                .map_err(|e| pexus_types::PexusError::External(format!("原生渲染失败: {e}")))?;
        }
        Commands::Status => {
            let data = serde_json::json!({
                "instance": rt.config.instance_id,
                "mode": rt.core.mode("cli").as_str(),
                "sessions": rt.sessions(),
                "tools": rt.core.catalog.visible_tools("cli", Mode::Standard).len(),
                "plugins": rt.plugin.list().len(),
                "halted": rt.is_halted(),
            });
            emit_info(output_json, &data, |d| {
                serde_json::to_string_pretty(d).unwrap()
            });
        }
        Commands::Call {
            name,
            args,
            session,
            mode,
        } => {
            rt.init_session(&session)?;
            let mode = Mode::parse(&mode)
                .ok_or_else(|| pexus_types::PexusError::Config("未知模式".into()))?;
            let arguments: serde_json::Value = serde_json::from_str(&args)
                .map_err(|e| pexus_types::PexusError::Config(format!("参数 JSON 非法: {e}")))?;
            let ctx = CausationContext::root(&session, mode);
            let result = rt.call_tool(&name, arguments, &ctx, mode)?;
            println!("{}", serde_json::to_string_pretty(&result).unwrap());
        }
        Commands::Tools { session, mode } => {
            rt.init_session(&session)?;
            let mode = Mode::parse(&mode).unwrap_or(Mode::Standard);
            let tools = rt.core.catalog.visible_tools(&session, mode);
            for t in tools {
                println!(
                    "{}\t{}\t{:?}\t{}",
                    t.name, t.plugin, t.side_effect, t.schema.description
                );
            }
        }
        Commands::Guide { session } => {
            rt.init_session(&session)?;
            println!("{}", rt.core.guide.load(&session, "main")?);
        }
        Commands::Mode { session, set } => {
            rt.init_session(&session)?;
            match set {
                Some(m) => {
                    let mode = Mode::parse(&m)
                        .ok_or_else(|| pexus_types::PexusError::Config("未知模式".into()))?;
                    rt.core.switch_mode(&session, mode, true)?;
                    println!("mode = {}", mode);
                }
                None => println!("mode = {}", rt.core.mode(&session)),
            }
        }
        Commands::Ledger { action } => match action {
            LedgerAction::Query {
                session,
                correlation,
                limit,
            } => {
                let q = CausalQuery {
                    session,
                    correlation_id: correlation,
                    limit,
                    ..Default::default()
                };
                for node in rt.ledger.query(&q) {
                    println!(
                        "{}\t{:?}\t{}\t{}",
                        node.event_id, node.event_type, node.session, node.causation_id
                    );
                }
            }
            LedgerAction::Stats => println!(
                "{}",
                serde_json::to_string_pretty(&rt.ledger.stats()).unwrap()
            ),
        },
        Commands::Policy { action } => match action {
            PolicyAction::List => println!(
                "{}",
                serde_json::to_string_pretty(&rt.policy.list()).unwrap()
            ),
            PolicyAction::Revoke { id } => rt.policy.revoke(&id)?,
        },
        Commands::Model { action } => match action {
            ModelAction::List => println!(
                "{}",
                serde_json::to_string_pretty(&rt.model.list_models()).unwrap()
            ),
            ModelAction::Probe { provider, model } => {
                let r = rt.model.probe(&provider, &model)?;
                println!("{}", serde_json::to_string_pretty(&r).unwrap());
            }
            ModelAction::SetDefault { provider, model } => {
                rt.model.set_default(&provider, &model)?
            }
            ModelAction::Allow { reference } => rt.model.allow(&reference)?,
        },
        Commands::Auth { action } => match action {
            AuthAction::List => {
                use pexus_bridge::RpcHandler;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rt.auth_status()).unwrap()
                );
            }
            AuthAction::Env { provider } => {
                let ids: Vec<String> = match provider {
                    Some(p) => vec![p],
                    None => pexus_model::builtin_providers()
                        .iter()
                        .map(|p| p.id.clone())
                        .collect(),
                };
                for id in ids {
                    let reference = format!("keyring://pexus/{id}");
                    match pexus_keyring::env_var_for_reference(&reference) {
                        Some(var) => println!(
                            "# {id}（临时/无 keyring 场景）：\nexport {var}='你的-{id}-key'\n"
                        ),
                        None => println!("# {id}: 无法推导环境变量名\n"),
                    }
                }
                println!("提示：设好环境变量后可直接 `pexus model probe <provider> <model>`；");
                println!("      想持久保存请用 `pexus auth setup <provider> --stdin`（写入系统钥匙串）。");
            }
            AuthAction::Setup {
                provider,
                key,
                stdin,
                model,
                no_probe,
            } => {
                use pexus_bridge::RpcHandler;

                // 1) 解析 provider 预设（未知 id 给出清晰可选列表）。
                let preset = pexus_model::builtin_provider(&provider).ok_or_else(|| {
                    pexus_types::PexusError::Config(format!(
                        "未知 provider '{provider}'，可选：{}",
                        pexus_model::builtin_providers()
                            .iter()
                            .map(|p| p.id.clone())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                })?;
                let chosen_model = model.unwrap_or_else(|| preset.models[0].clone());

                // 2) 读取 key：--stdin 优先，其次 --key，最后沿用已配置值。
                let secret = if stdin {
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line).map_err(|e| {
                        pexus_types::PexusError::Io(format!("读取 stdin 失败: {e}"))
                    })?;
                    let trimmed = line.trim().to_string();
                    if trimmed.is_empty() {
                        return Err(pexus_types::PexusError::Config("stdin 未提供 key".into()));
                    }
                    trimmed
                } else if let Some(k) = key {
                    // [v0.6.0 Medium] 明确警告明文 key 的暴露面，引导改用 --stdin。
                    eprintln!(
                        "警告：--key 会把密钥暴露在 shell 历史与其他进程的 ps 输出中；\
                         建议改用 --stdin 或环境变量。"
                    );
                    k.trim().to_string()
                } else {
                    String::new()
                };

                let reference = preset.api_key_ref.clone().unwrap_or_default();
                if !secret.is_empty() {
                    if reference.is_empty() {
                        return Err(pexus_types::PexusError::Config(
                            "该 provider 未定义凭证引用".into(),
                        ));
                    }
                    match rt.key_provider.set(&reference, &secret) {
                        Ok(()) => println!("✓ 已写入系统钥匙串: {reference}"),
                        Err(e) => {
                            // 会话缓存已让当前流程可用；仅持久保存失败。
                            println!("⚠ 本会话已生效，但系统钥匙串持久保存失败: {e}");
                            println!("  提示：可用 `pexus auth env {provider}` 查看环境变量方式长期配置。");
                        }
                    }
                } else {
                    // 未给 key：仅校验现有来源（环境变量或已存 keyring）。
                    let status = rt.auth_status();
                    let found = status["providers"]
                        .as_array()
                        .and_then(|arr| arr.iter().find(|p| p["id"] == provider))
                        .map(|p| p["configured"].as_bool().unwrap_or(false))
                        .unwrap_or(false);
                    if !found {
                        return Err(pexus_types::PexusError::Config(format!(
                            "未提供 key 且未检测到现有凭证。用 --stdin 传入，或先设置环境变量 {}",
                            pexus_keyring::env_var_for_reference(&reference).unwrap_or_default()
                        )));
                    }
                    println!("✓ 沿用已配置凭证: {provider}");
                }

                // 3) 确保 provider 已进入 router（生产后端已预载，重复 add 幂等忽略）。
                let _ = rt.model.add_provider(preset.clone());

                if no_probe {
                    println!("✓ 已跳过探测（--no-probe）");
                    return Ok(());
                }

                // 4) 探测 → 设为默认 → 加白名单（set_default 内部强制探测成功）。
                let probe = rt.model.probe(&provider, &chosen_model)?;
                if !probe.ok {
                    return Err(pexus_types::PexusError::Config(format!(
                        "探测失败({:?})，未设为默认。HTTP={:?}",
                        probe.failure, probe.http_status
                    )));
                }
                rt.model.set_default(&provider, &chosen_model)?;
                rt.model.allow(&format!("{provider}:{chosen_model}"))?;
                println!("✓ 探测通过，已设为默认并加入白名单: {provider}:{chosen_model}");

                // 5) 只打印脱敏指纹，绝不回显 key 明文。
                let status = rt.auth_status();
                if let Some(p) = status["providers"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|p| p["id"] == provider))
                {
                    println!("  来源={} 指纹={}", p["source"], p["fingerprint"]);
                }
            }
            AuthAction::Remove { provider } => {
                let reference = format!("keyring://pexus/{provider}");
                rt.key_provider.delete(&reference)?;
                println!("✓ 已删除凭证: {reference}（若曾设环境变量，请自行 unset）");
            }
        },
        Commands::Benchmark { action } => match action {
            BenchmarkAction::List => println!("{}", rt.benchmark.list().join("\n")),
            BenchmarkAction::Run { suite } => {
                let r = rt
                    .benchmark
                    .run(&suite, &pexus_benchmark::BenchmarkConfig::default())?;
                println!("{}", serde_json::to_string_pretty(&r).unwrap());
            }
            BenchmarkAction::Compare { suite } => {
                let c = rt.benchmark.compare(&suite)?;
                println!("{}", serde_json::to_string_pretty(&c).unwrap());
            }
            BenchmarkAction::Export { suite } => println!("{}", rt.benchmark.export(&suite)?),
        },
        Commands::Unifychat { action } => match action {
            UnifychatAction::Detect { path } => {
                println!("{:?}", pexus_unifychat::detect(&path)?);
            }
            UnifychatAction::Import {
                source,
                path,
                dry_run,
                yes,
                expect_hash,
            } => {
                let src = ChatSource::parse(&source)
                    .ok_or_else(|| pexus_types::PexusError::Config("未知来源".into()))?;
                if dry_run || !yes {
                    // 人性化默认：先给出可读预览，避免"一条命令悄悄写入"或"静默确认"。
                    let preview = rt.unifychat.preview(src, &path)?;
                    println!("导入预览 · {}", preview.path);
                    println!("  来源        : {}", preview.source.as_str());
                    println!(
                        "  会话/消息   : {} / {}",
                        preview.conversation_count, preview.message_count
                    );
                    println!("  已导入(跳过): {}", preview.already_imported);
                    if preview.sensitive_fields.is_empty() {
                        println!("  敏感字段    : 未发现");
                    } else {
                        println!(
                            "  敏感字段    : {}（写入时自动脱敏）",
                            preview.sensitive_fields.join(", ")
                        );
                    }
                    if !yes {
                        println!("\n确认导入请加 --yes；仅查看预览无需改动。");
                    }
                    // 输出内容哈希：确认时可用 --expect-hash 绑定，防止预览后文件被替换。
                    match pexus_unifychat::UnifyChat::file_content_hash(&path) {
                        Ok(h) => println!("  内容哈希    : {h}（确认时可加 --expect-hash {h}）"),
                        Err(_) => {}
                    }
                    println!("\n{}", serde_json::to_string_pretty(&preview).unwrap());
                } else {
                    let p = match &expect_hash {
                        Some(h) => rt.unifychat.import_verified(src, &path, false, true, h)?,
                        None => rt.unifychat.import(src, &path, false, true)?,
                    };
                    println!(
                        "导入完成 · {}：{} 会话 / {} 消息",
                        p.path, p.conversation_count, p.message_count
                    );
                }
            }
            UnifychatAction::Sync { source } => {
                let src = ChatSource::parse(&source)
                    .ok_or_else(|| pexus_types::PexusError::Config("未知来源".into()))?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rt.unifychat.sync(src, None)?).unwrap()
                );
            }
            UnifychatAction::Status => println!(
                "{}",
                serde_json::to_string_pretty(&rt.unifychat.status()).unwrap()
            ),
        },
        Commands::Remote { action } => match action {
            RemoteAction::List => println!(
                "{}",
                serde_json::to_string_pretty(&rt.remote.targets()).unwrap()
            ),
            RemoteAction::Exec { target, command } => {
                let ctx = CausationContext::root("cli", Mode::Standard);
                let r = rt.remote.exec(&target, &command, None, 5_000, &ctx)?;
                println!("{}", serde_json::to_string_pretty(&r).unwrap());
            }
            RemoteAction::Disconnect { target } => {
                rt.remote
                    .disconnect(&target, &CausationContext::default())?;
            }
        },
        Commands::Forge { action } => match action {
            ForgeAction::Draft { intent } => {
                let d = rt.forge.draft(intent, "model:cli")?;
                println!("{}", serde_json::to_string_pretty(&d).unwrap());
            }
            ForgeAction::Test { id } => {
                let d = rt.forge.test(&id)?;
                println!("{}", serde_json::to_string_pretty(&d).unwrap());
            }
            ForgeAction::Present { id } => println!(
                "{}",
                serde_json::to_string_pretty(&rt.forge.present(&id)?).unwrap()
            ),
            ForgeAction::Install { id } => {
                let g = rt.forge.approve_and_install(&id)?;
                println!("installed {}", g.id);
            }
        },
        Commands::Mcp { transport } => {
            let bridge = Bridge::new(rt.clone(), None);
            match transport {
                McpTransport::Stdio => bridge.serve_stdio()?,
                McpTransport::Http { port } => {
                    println!(" listening on 127.0.0.1:{port}");
                    bridge.serve_loopback(port)?;
                }
            }
        }
        Commands::Mesh { action } => {
            match action {
                MeshAction::Identity => {
                    let data = serde_json::json!({
                        "npub": rt.mesh.npub(),
                        "public_hex": rt.mesh.identity().public_hex(),
                        "relays": rt.mesh.relay_urls(),
                    });
                    emit_info(output_json, &data, |d| {
                        serde_json::to_string_pretty(d).unwrap()
                    });
                }
                MeshAction::Status => {
                    let data = rt.mesh.status();
                    emit_info(output_json, &data, |d| {
                        serde_json::to_string_pretty(d).unwrap()
                    });
                }
                MeshAction::Conversations => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&rt.mesh.conversations()).unwrap()
                    );
                }
                MeshAction::Messages { peer } => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&rt.mesh.messages(peer.as_deref())).unwrap()
                    );
                }
                MeshAction::Send {
                    to,
                    text,
                    peer_addr,
                } => {
                    use pexus_bridge::RpcHandler;
                    let result = rt.mesh_send(&to, &text, peer_addr.as_deref())?;
                    println!("{}", serde_json::to_string_pretty(&result).unwrap());
                }
                MeshAction::Flush => {
                    use pexus_bridge::RpcHandler;
                    let sent = rt.mesh_flush()?;
                    println!("已补发 {sent} 条离线消息");
                }
                MeshAction::AddRelay { url } => {
                    use pexus_bridge::RpcHandler;
                    rt.mesh_add_relay(&url)?;
                    println!("已添加 relay: {url}");
                }
                MeshAction::Serve { addr } => {
                    // 常驻模式：在专属 tokio runtime 上启动监听，主线程 park 等待。
                    let base = rt.config.base_dir.clone();
                    let runtime = tokio::runtime::Builder::new_multi_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| {
                            pexus_types::PexusError::Io(format!("runtime 构建失败: {e}"))
                        })?;
                    let listen_addr = runtime.block_on(async move {
                        let identity = pexus_mesh::MeshNode::load_or_create_identity(
                            &base.join("cache/mesh/nsec"),
                        )?;
                        let relays: Vec<String> =
                            std::fs::read_to_string(base.join("cache/mesh/relays.json"))
                                .ok()
                                .and_then(|s| serde_json::from_str(&s).ok())
                                .unwrap_or_default();
                        let node = std::sync::Arc::new(pexus_mesh::MeshNode::new_with_store(
                            identity,
                            pexus_mesh::MeshConfig {
                                listen_addr: addr,
                                relays,
                                ..Default::default()
                            },
                            Some(base.join("cache/mesh/inbox.json")),
                        ));
                        node.clone().start().await?;
                        let bound = node.listen_addr();
                        println!("mesh 监听 {bound} npub={}", node.npub());
                        Ok::<String, pexus_types::PexusError>(bound)
                    })?;
                    let _ = listen_addr;
                    println!("按 Ctrl+C 停止");
                    loop {
                        std::thread::park();
                    }
                }
            }
        }
        Commands::Halt { reason } => {
            rt.halt(reason.as_deref().unwrap_or("cli halt"))?;
            println!("halted");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [v0.4.0] Agent 友好输出：JSON 信封结构稳定，便于程序解析。
    #[test]
    fn json_envelope_is_stable() {
        let ok = json_envelope(true, serde_json::json!({"tools": 15}));
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["data"]["tools"], 15);
        let err = json_envelope(false, serde_json::json!({"message": "bad"}));
        assert_eq!(err["ok"], false);
        assert_eq!(err["data"]["message"], "bad");
        // 字段固定为 ok + data，不随内容漂移。
        let obj = ok.as_object().unwrap();
        assert_eq!(obj.len(), 2);
        assert!(obj.contains_key("ok") && obj.contains_key("data"));
    }
}
