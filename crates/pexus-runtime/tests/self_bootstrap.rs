//! Pexus 操作 Pexus（自举）：一个真实 Pexus 实例通过另一个实例的 MCP RPC
//! 协议驱动其完成完整工作链，全程不依赖任何外部大模型。
//!
//! 这正是"key 只够小请求时"的兜底：把 Pexus 的协议能力当作驱动源，
//! 让 Pexus A 通过 JSON-RPC 编排 Pexus B 的 列工具 → 真实调用 → 派生子代理
//! → 模式切换 → 查账本 → UnifyChat 同步，证明运行时可自持运作。

use std::sync::Arc;

use pexus_bridge::Bridge;
use pexus_keyring::MemoryKeyProvider;
use pexus_runtime::PexusRuntime;
use pexus_types::config::RuntimeConfig;

fn instance(tag: &str) -> Arc<PexusRuntime> {
    PexusRuntime::new_production(
        RuntimeConfig::new(
            std::env::temp_dir().join(format!("px-selfboot-{tag}-{}", pexus_types::new_id())),
        ),
        Arc::new(MemoryKeyProvider::new()),
    )
    .unwrap()
}

/// 通过 HTTP JSON-RPC 调用被驱动实例 B。
/// 传输失败/响应非法返回 None，供就绪探测容忍连接竞态；正式调用用 `rpc` 包装为 panic。
fn rpc_try(
    port: u16,
    method: &str,
    params: serde_json::Value,
    id: u64,
) -> Option<serde_json::Value> {
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": id, "method": method, "params": params,
    })
    .to_string();
    let resp = ureq::post(&format!("http://127.0.0.1:{port}/mcp"))
        .set("Content-Type", "application/json")
        .send_string(&body)
        .ok()?;
    let s = resp.into_string().ok()?;
    serde_json::from_str(&s).ok()
}

/// 正式 RPC 调用：任何传输/协议失败都视为测试失败。
fn rpc(port: u16, method: &str, params: serde_json::Value, id: u64) -> serde_json::Value {
    rpc_try(port, method, params, id).unwrap_or_else(|| panic!("RPC {method} 传输失败或响应非法"))
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[test]
fn pexus_drives_pexus_full_work_chain() {
    // ---- 被驱动实例 B：真实 Runtime + MCP HTTP 服务 ----
    let b = instance("driven");
    b.init_session("selfboot").unwrap();
    let port = free_port();
    let bridge_b = Bridge::new(b.clone(), None);
    let server = std::thread::spawn(move || {
        let _ = bridge_b.serve_loopback(port);
    });
    // 等待服务就绪：serve_loopback 在独立线程里 bind，第一次探测很可能早于监听，
    // 必须用可容忍连接失败的 rpc_try 轮询，否则会因 Connection refused 立即 panic。
    let mut ready = false;
    for _ in 0..100 {
        let pong = rpc_try(port, "ping", serde_json::json!({}), 0)
            .and_then(|v| v["result"]["pong"].as_bool())
            .unwrap_or(false);
        if pong {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    assert!(ready, "MCP loopback 服务未在 4 秒内就绪");

    // ---- 驱动实例 A：也用真实 Pexus Runtime，记录自己的因果账本 ----
    let a = instance("driver");
    a.init_session("driver").unwrap();
    let a_ctx = pexus_types::events::CausationContext::root("driver", pexus_types::Mode::Standard);

    let mut id = 1u64;
    let mut step = |method: &str,
                    params: serde_json::Value,
                    a: &PexusRuntime,
                    a_ctx: &pexus_types::events::CausationContext|
     -> serde_json::Value {
        let v = rpc(port, method, params, id);
        id += 1;
        // A 把每一步驱动动作写入自己的账本（通过工具调用产生因果事件）。
        let _ = a.call_tool(
            "ledger.stats",
            serde_json::json!({"step": method}),
            a_ctx,
            pexus_types::Mode::Standard,
        );
        v
    };

    // 1. 协议握手
    let init = step("initialize", serde_json::json!({}), &a, &a_ctx);
    assert_eq!(init["result"]["serverInfo"]["name"], "pexus");

    // 2. 观察 B 初始状态
    let s0 = step("system/status", serde_json::json!({}), &a, &a_ctx);
    let events0 = s0["result"]["ledger"]["events"].as_u64().unwrap_or(0);
    assert_eq!(s0["result"]["halted"], false);

    // 3. 发现 B 的能力
    let tools = step("tools/list", serde_json::json!({}), &a, &a_ctx);
    let n_tools = tools["result"]["tools"]
        .as_array()
        .map(|x| x.len())
        .unwrap_or(0);
    assert!(n_tools > 0, "B 应暴露工具");

    // 4. 真实调用 B 的工具（带因果关联）
    let call = step(
        "tools/call",
        serde_json::json!({
            "name": "echo",
            "arguments": {"text": "A→B 自举调用"},
            "correlation_id": "boot-corr-1",
        }),
        &a,
        &a_ctx,
    );
    assert!(call["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .contains("A→B 自举调用"));
    assert_eq!(call["result"]["correlation_id"], "boot-corr-1");

    // 5. A 让 B 派生子代理
    let spawn = step(
        "subagents/spawn",
        serde_json::json!({"task": "A 委托 B 做账本分析", "depth": 0}),
        &a,
        &a_ctx,
    );
    assert!(
        spawn["result"]["subagent"].is_object(),
        "B 派生子代理失败: {spawn}"
    );
    let subs = step("subagents/list", serde_json::json!({}), &a, &a_ctx);
    assert!(
        subs["result"]["subagents"]
            .as_array()
            .map(|x| x.len())
            .unwrap_or(0)
            >= 1
    );

    // 6. A 切换 B 到 PTC 模式并验证能力收缩，再切回
    let m1 = step(
        "pexus/mode",
        serde_json::json!({"target": "ptc"}),
        &a,
        &a_ctx,
    );
    assert_eq!(m1["result"]["mode"], "ptc");
    let tools_ptc = step("tools/list", serde_json::json!({}), &a, &a_ctx);
    let n_ptc = tools_ptc["result"]["tools"]
        .as_array()
        .map(|x| x.len())
        .unwrap_or(0);
    assert!(n_ptc < n_tools, "PTC 模式应收缩工具: {n_tools} → {n_ptc}");
    let m2 = step(
        "pexus/mode",
        serde_json::json!({"target": "standard"}),
        &a,
        &a_ctx,
    );
    assert_eq!(m2["result"]["mode"], "standard");

    // 7. A 读取 B 的 UnifyChat 状态并触发同步
    let u = step("unifychat/status", serde_json::json!({}), &a, &a_ctx);
    assert!(u["result"]["by_source"].is_object());
    let sync = step(
        "unifychat/sync",
        serde_json::json!({"source": "workbuddy"}),
        &a,
        &a_ctx,
    );
    assert!(
        sync["result"]["watermark"].is_object(),
        "B 同步失败: {sync}"
    );

    // 8. 验证整条链在 B 侧产生真实账本事件（因果可审计）
    let s1 = step("system/status", serde_json::json!({}), &a, &a_ctx);
    let events1 = s1["result"]["ledger"]["events"].as_u64().unwrap_or(0);
    assert!(
        events1 > events0,
        "工作链应在 B 侧落账: {events0} → {events1}"
    );

    // 9. 驱动者 A 自己始终健康，且未使用任何外部大模型凭证。
    assert!(!a.is_halted());
    assert!(!b.is_halted());

    drop(server);
}
