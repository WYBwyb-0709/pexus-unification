//! 端到端演示：启动运行时 → 会话 → 工具调用 → PTC 展开 → 急停。

use pexus_runtime::PexusRuntime;
use pexus_types::config::RuntimeConfig;
use pexus_types::events::CausationContext;
use pexus_types::Mode;
use std::sync::Arc;

fn main() -> pexus_types::Result<()> {
    let home = std::env::temp_dir().join(format!("pexus-demo-{}", pexus_types::new_id()));
    let rt = PexusRuntime::new(RuntimeConfig::new(home))?;
    rt.init_session("demo")?;

    let ctx = CausationContext::root("demo", Mode::Standard);
    let r = rt.call_tool(
        "echo",
        serde_json::json!({"text": "hello pexus"}),
        &ctx,
        Mode::Standard,
    )?;
    println!(
        "standard echo: {}",
        serde_json::to_string(&r.content).unwrap_or_default()
    );

    rt.core.switch_mode("demo", Mode::Ptc, false)?;
    let ctx = CausationContext::root("demo", Mode::Ptc);
    let blocked = rt.call_tool("echo", serde_json::json!({"text":"x"}), &ctx, Mode::Ptc)?;
    println!("ptc before enable: ok={}", blocked.ok);
    rt.call_tool(
        "tool.enable",
        serde_json::json!({"name":"echo"}),
        &ctx,
        Mode::Ptc,
    )?;
    let allowed = rt.call_tool(
        "echo",
        serde_json::json!({"text":"after enable"}),
        &ctx,
        Mode::Ptc,
    )?;
    println!("ptc after enable: ok={}", allowed.ok);

    println!(
        "ledger stats: {}",
        serde_json::to_string(&rt.ledger.stats()).unwrap_or_default()
    );
    let _ = Arc::strong_count(&rt.core);
    rt.halt("demo done")?;
    println!("halted: {}", rt.is_halted());
    Ok(())
}
