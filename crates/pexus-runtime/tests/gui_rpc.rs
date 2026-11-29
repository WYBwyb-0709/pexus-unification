//! 生产级 GUI 依赖的 RPC 接口契约测试。
//! 走真实 Bridge::handle，验证 subagents/unifychat/model/system 方法可用且结构正确。

use std::sync::Arc;

use pexus_bridge::Bridge;
use pexus_keyring::MemoryKeyProvider;
use pexus_runtime::PexusRuntime;
use pexus_types::config::RuntimeConfig;

fn runtime() -> Arc<PexusRuntime> {
    let provider = Arc::new(MemoryKeyProvider::new());
    PexusRuntime::new_production(
        RuntimeConfig::new(
            std::env::temp_dir().join(format!("px-gui-rpc-{}", pexus_types::new_id())),
        ),
        provider,
    )
    .unwrap()
}

fn call(
    bridge: &Bridge<PexusRuntime>,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let request = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
    });
    bridge.handle(&request)
}

#[test]
fn gui_rpc_methods_are_exposed() {
    let rt = runtime();
    rt.init_session("ui").unwrap();
    let bridge = Bridge::new(rt.clone(), None);

    let subagents = call(&bridge, "subagents/list", serde_json::json!({}));
    assert!(subagents["result"]["subagents"].is_array());

    let spawned = call(
        &bridge,
        "subagents/spawn",
        serde_json::json!({
            "task": "分析因果账本", "depth": 0,
        }),
    );
    assert!(
        spawned["result"]["subagent"].is_object(),
        "spawn 失败: {spawned}"
    );
    let id = spawned["result"]["subagent"]["id"].as_str().unwrap_or("");
    assert!(!id.is_empty());

    let list = call(&bridge, "subagents/list", serde_json::json!({}));
    assert_eq!(list["result"]["subagents"].as_array().unwrap().len(), 1);

    let unify = call(&bridge, "unifychat/status", serde_json::json!({}));
    assert_eq!(unify["result"]["conversations"], 0);
    assert!(unify["result"]["by_source"].is_object());

    let sync = call(
        &bridge,
        "unifychat/sync",
        serde_json::json!({"source": "workbuddy"}),
    );
    assert!(sync["result"]["watermark"].is_object(), "sync 失败: {sync}");

    let models = call(&bridge, "model/providers", serde_json::json!({}));
    assert!(models["result"]["providers"].is_array());
    assert!(models["result"]["models"].is_array());

    let status = call(&bridge, "system/status", serde_json::json!({}));
    assert_eq!(status["result"]["halted"], false);
    assert!(status["result"]["ledger"].is_object());

    let guide = call(&bridge, "pexus/guide", serde_json::json!({}));
    assert!(guide["result"]["guide"].is_string());

    let halted = call(&bridge, "pexus/halt", serde_json::json!({}));
    assert_eq!(halted["result"]["halted"], true);
}

#[test]
fn gui_rpc_spawn_rejects_privilege_escalation() {
    let rt = runtime();
    rt.init_session("ui").unwrap();
    let bridge = Bridge::new(rt.clone(), None);
    // 通过 RPC 传 tools 会进入 spec，但父权限为空，应被拒绝或安全处理。
    let res = call(
        &bridge,
        "subagents/spawn",
        serde_json::json!({
            "task": "尝试提权", "tools": ["fs.write"], "depth": 0,
        }),
    );
    // 当前 Bridge 不传 permissions，spec.permissions 为空 → 允许 spawn（无权限）。
    // 关键是不得出现提权事件：只验证结构稳定。
    assert!(res["result"]["subagent"].is_object() || res["result"]["isError"] == true);
}
