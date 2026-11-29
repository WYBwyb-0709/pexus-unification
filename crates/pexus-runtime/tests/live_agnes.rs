//! Agnes 2.5 Flash 真实外网集成测试。
//!
//! 运行方式：
//!   AGNES_API_KEY=sk-... cargo test -p pexus-runtime --test live_agnes -- --ignored --nocapture
//!
//! key 只从环境变量读取，不写入源码、配置或账本。默认 cargo test 不会执行这些用例。
//! 端点：https://apihub.agnes-ai.com/v1（OpenAI 兼容 Chat Completions）。

use std::sync::Arc;

use pexus_keyring::{KeyProvider, MemoryKeyProvider};
use pexus_runtime::PexusRuntime;
use pexus_types::config::RuntimeConfig;
use pexus_types::events::{CausalQuery, EventType};
use pexus_types::external::{ChatMessage, ChatRequest, ModelProvider};

const KEY_REF: &str = "keyring://pexus/agnes";

fn live_key() -> String {
    match std::env::var("AGNES_API_KEY") {
        Ok(key) if !key.trim().is_empty() => key.trim().to_string(),
        _ => panic!("需要设置 AGNES_API_KEY 才能运行 live 测试"),
    }
}

fn runtime(key: &str) -> Arc<PexusRuntime> {
    let provider = Arc::new(MemoryKeyProvider::new());
    provider.set(KEY_REF, key).unwrap();
    PexusRuntime::new_production(
        RuntimeConfig::new(
            std::env::temp_dir().join(format!("px-live-agnes-{}", pexus_types::new_id())),
        ),
        provider,
    )
    .unwrap()
}

fn provider() -> ModelProvider {
    ModelProvider {
        id: "agnes".into(),
        base_url: "https://apihub.agnes-ai.com/v1".into(),
        api_key_ref: Some(KEY_REF.into()),
        models: vec!["agnes-2.5-flash".into()],
        allowed: true,
        free_probe: false,
    }
}

#[test]
#[ignore = "live: 需要 AGNES_API_KEY 与外网"]
fn live_agnes_25_flash_probe_default_chat_and_ledger() {
    let key = live_key();
    let rt = runtime(&key);
    rt.model.add_provider(provider()).unwrap();
    rt.model.allow("agnes:agnes-2.5-flash").unwrap();

    // 1) 真实探测：Agnes 把思考链放在 reasoning_content，探测可用判定必须识别。
    let probe = rt.model.probe("agnes", "agnes-2.5-flash").unwrap();
    println!(
        "[probe] status={:?} ok={} tokens={} latency={}ms failure={:?}",
        probe.http_status, probe.ok, probe.estimated_tokens, probe.latency_ms, probe.failure
    );
    assert_eq!(probe.http_status, Some(200));
    assert!(probe.ok, "探测失败: {:?}", probe.failure);
    assert!(probe.failure.is_none());

    // 2) 探测成功才允许设为默认，并经过白名单选择。
    rt.model.set_default("agnes", "agnes-2.5-flash").unwrap();
    let selected = rt.model.select(None).unwrap();
    assert_eq!(selected.as_str(), "agnes:agnes-2.5-flash");

    // 3) 真实推理：强制输出 PONG，验证 served_model / usage / reasoning。
    let response = rt
        .model
        .chat(
            &selected,
            &ChatRequest::new(
                "agnes-2.5-flash",
                vec![
                    ChatMessage::system(
                        "You are a terse test oracle. Reply only with the requested token.",
                    ),
                    ChatMessage::user("Reply with exactly: PONG"),
                ],
            ),
        )
        .unwrap();
    println!(
        "[chat] served_model={} finish={} usage={:?} latency={}ms reasoning={:?} content={:?}",
        response.served_model,
        response.finish_reason,
        response.usage,
        response.latency_ms,
        response.reasoning,
        response.content
    );
    assert_eq!(response.served_model, "agnes-2.5-flash");
    assert!(!response.content.trim().is_empty());
    assert!(
        response.content.to_ascii_uppercase().contains("PONG"),
        "模型未按指令回复: {}",
        response.content
    );
    assert!(response.usage.total_tokens > 0);

    // 4) 探测与推理摘要落入账本，且不含正文与 key 原文。
    let nodes = rt.ledger.query(&CausalQuery::default());
    assert!(
        nodes.iter().any(|n| n.event_type == EventType::ModelProbe),
        "缺少 model_probe 事件"
    );
    assert!(
        nodes.iter().any(|n| n.event_type == EventType::ModelChat),
        "缺少 model_chat 事件"
    );
    let dump = serde_json::to_string(&nodes).unwrap();
    assert!(!dump.contains("PONG"), "账本摘要不应包含模型正文");
    assert!(!dump.contains(&key), "账本不应包含 key 原文");
}
