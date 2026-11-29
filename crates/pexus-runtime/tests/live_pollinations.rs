//! Pollinations 真实外网集成测试。
//!
//! 运行方式：
//!   POLLINATIONS_API_KEY=sk_... cargo test -p pexus-runtime --test live_pollinations -- --ignored --nocapture
//!
//! key 只从环境变量读取，不写入源码、配置或账本。默认 cargo test 不会执行这些用例。

use std::sync::Arc;

use pexus_keyring::{KeyProvider, MemoryKeyProvider};
use pexus_runtime::PexusRuntime;
use pexus_types::config::RuntimeConfig;
use pexus_types::events::{CausalQuery, EventType};
use pexus_types::external::{ChatMessage, ChatRequest, ModelProvider, ModelRef, ProbeFailure};

const KEY_REF: &str = "keyring://pexus/pollinations";

fn live_key() -> String {
    match std::env::var("POLLINATIONS_API_KEY") {
        Ok(key) if !key.trim().is_empty() => key.trim().to_string(),
        _ => panic!("需要设置 POLLINATIONS_API_KEY 才能运行 live 测试"),
    }
}

fn runtime(key: &str) -> Arc<PexusRuntime> {
    let provider = Arc::new(MemoryKeyProvider::new());
    provider.set(KEY_REF, key).unwrap();
    PexusRuntime::new_production(
        RuntimeConfig::new(std::env::temp_dir().join(format!("px-live-{}", pexus_types::new_id()))),
        provider,
    )
    .unwrap()
}

fn provider() -> ModelProvider {
    ModelProvider {
        id: "pollinations".into(),
        base_url: "https://gen.pollinations.ai/v1".into(),
        api_key_ref: Some(KEY_REF.into()),
        models: vec![
            "openai-large".into(),
            "openai/gpt-oss-20b".into(),
            "community/ZapGaming/gpt-oss-120b-ultrafast".into(),
        ],
        allowed: true,
        free_probe: false,
    }
}

#[test]
#[ignore = "live: 需要 POLLINATIONS_API_KEY 与外网"]
fn live_openai_large_probe_default_chat_and_ledger() {
    let rt = runtime(&live_key());
    rt.model.add_provider(provider()).unwrap();
    rt.model.allow("pollinations:openai-large").unwrap();

    // 1) 真实探测：注意 openai-large 实际映射到 gpt-5.5，不是 120B。
    let probe = rt.model.probe("pollinations", "openai-large").unwrap();
    println!(
        "[probe] status={:?} ok={} tokens={} latency={}ms",
        probe.http_status, probe.ok, probe.estimated_tokens, probe.latency_ms
    );
    assert_eq!(probe.http_status, Some(200));
    assert!(probe.ok, "探测失败: {:?}", probe.failure);
    assert!(probe.failure.is_none());

    // 2) 探测成功才允许设为默认，并经过白名单选择。
    rt.model
        .set_default("pollinations", "openai-large")
        .unwrap();
    let selected = rt.model.select(None).unwrap();
    assert_eq!(selected.as_str(), "pollinations:openai-large");

    // 3) 真实推理。
    let response = rt
        .model
        .chat(
            &selected,
            &ChatRequest::new(
                "openai-large",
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
        "[chat] served_model={} finish={} usage={:?} latency={}ms content={:?}",
        response.served_model,
        response.finish_reason,
        response.usage,
        response.latency_ms,
        response.content
    );
    assert!(!response.content.trim().is_empty());
    assert!(
        response.content.to_ascii_uppercase().contains("PONG"),
        "模型未按指令回复: {}",
        response.content
    );
    assert!(response.usage.total_tokens > 0);

    // 4) 探测与推理都以摘要落入因果账本。
    let nodes = rt.ledger.query(&CausalQuery::default());
    assert!(
        nodes.iter().any(|n| n.event_type == EventType::ModelProbe),
        "缺少 model_probe 事件"
    );
    assert!(
        nodes.iter().any(|n| n.event_type == EventType::ModelChat),
        "缺少 model_chat 事件"
    );
}

#[test]
#[ignore = "live: 需要 POLLINATIONS_API_KEY 与外网"]
fn live_gpt_oss_120b_soft_failure_is_classified() {
    let rt = runtime(&live_key());
    rt.model.add_provider(provider()).unwrap();
    let reference =
        ModelRef::parse("pollinations:community/ZapGaming/gpt-oss-120b-ultrafast").unwrap();
    rt.model.allow(reference.as_str().as_str()).unwrap();

    // 该网关对额度不足返回 HTTP 200 + 正文提示，旧逻辑会误判成功。
    let probe = rt
        .model
        .probe(&reference.provider, &reference.model)
        .unwrap();
    println!(
        "[120b probe] status={:?} ok={} failure={:?} note={:?}",
        probe.http_status, probe.ok, probe.failure, probe.note
    );
    assert_eq!(probe.http_status, Some(200));
    assert!(!probe.ok, "HTTP 200 的欠费响应不得判为可用");
    assert_eq!(
        probe.failure,
        Some(ProbeFailure::Quota),
        "软失败必须分类为 Quota"
    );

    // 探测失败的模型禁止设为默认。
    assert!(rt
        .model
        .set_default(&reference.provider, &reference.model)
        .is_err());
    assert!(rt.model.default_model().is_none());

    // 即使显式指定，真实推理也应被网关错误分类拦下。
    let err = rt
        .model
        .chat(
            &reference,
            &ChatRequest::new(&reference.model, vec![ChatMessage::user("ping")]),
        )
        .unwrap_err();
    println!("[120b chat] error={err}");
    assert!(err.to_string().contains("Quota"), "错误信息应包含 Quota");
}

#[test]
#[ignore = "live: 需要 POLLINATIONS_API_KEY 与外网"]
fn live_gpt_oss_20b_reasoning_chat() {
    let rt = runtime(&live_key());
    rt.model.add_provider(provider()).unwrap();
    let reference = ModelRef::parse("pollinations:openai/gpt-oss-20b").unwrap();
    rt.model.allow(reference.as_str().as_str()).unwrap();

    let probe = rt
        .model
        .probe(&reference.provider, &reference.model)
        .unwrap();
    println!(
        "[oss20b probe] ok={} status={:?}",
        probe.ok, probe.http_status
    );
    assert!(probe.ok, "OSS 20B 探测失败: {:?}", probe.failure);

    let response = rt
        .model
        .chat(
            &reference,
            &ChatRequest::new(
                &reference.model,
                vec![ChatMessage::user("Reply with exactly: PONG")],
            ),
        )
        .unwrap();
    println!(
        "[oss20b chat] served={} finish={} reasoning={:?} content={:?} usage={:?}",
        response.served_model,
        response.finish_reason,
        response.reasoning,
        response.content,
        response.usage
    );
    // gpt-oss 系列可能只给 reasoning 字段而 content 为空。
    assert!(
        !response.content.trim().is_empty() || response.reasoning.is_some(),
        "OSS 模型未返回任何内容"
    );
    assert!(response.usage.total_tokens > 0);
}
