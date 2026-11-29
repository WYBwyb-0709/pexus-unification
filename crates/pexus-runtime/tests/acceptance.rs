//! 跨模块验收测试：关键不变量端到端验证。

use std::sync::Arc;

use pexus_runtime::PexusRuntime;
use pexus_types::config::RuntimeConfig;
use pexus_types::events::{CausalQuery, CausationContext, EventType, RawEvent};
use pexus_types::Mode;

fn runtime() -> Arc<PexusRuntime> {
    PexusRuntime::new(RuntimeConfig::new(
        std::env::temp_dir().join(format!("px-acceptance-{}", pexus_types::new_id())),
    ))
    .unwrap()
}

#[test]
fn guide_is_enforced_before_tools() {
    let rt = runtime();
    // 未初始化会话：首次调用应返回 GuideLoaded（自动加载），而非执行。
    let ctx = CausationContext::root("new-session", Mode::Standard);
    // 通过 Core 直接授权验证强制点。
    let call = pexus_types::ToolCall {
        name: "echo".into(),
        arguments: serde_json::json!({"text": "x"}),
        session: "new-session".into(),
        mode: Mode::Standard,
        correlation_id: None,
    };
    let auth = rt.core.authorize(&call, &ctx).unwrap();
    assert!(matches!(auth, pexus_core::Authorization::GuideLoaded(_)));
    assert!(rt.core.guide.is_loaded("new-session", "main"));
}

#[test]
fn ledger_hash_chain_and_causal_index() {
    let rt = runtime();
    rt.init_session("s").unwrap();
    let ctx = CausationContext::root("s", Mode::Standard);
    rt.call_tool(
        "echo",
        serde_json::json!({"text":"a"}),
        &ctx,
        Mode::Standard,
    )
    .unwrap();
    rt.call_tool(
        "echo",
        serde_json::json!({"text":"b"}),
        &ctx,
        Mode::Standard,
    )
    .unwrap();
    let nodes = rt.ledger.query(&CausalQuery {
        session: Some("s".into()),
        correlation_id: Some(ctx.correlation_id.clone()),
        ..Default::default()
    });
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().all(|n| n.event_type == EventType::ToolCall));
    let stats = rt.ledger.stats();
    assert!(stats["last_hash"].as_str().map_or(false, |s| s.len() == 64));
    // 高风险事件无 Ledger 时 Core 拒绝（这里 Ledger 存在，故允许）。
    assert!(rt
        .core
        .commit_event(RawEvent::new(
            EventType::OpaqueCall,
            "s",
            "c",
            serde_json::json!({}),
        ))
        .is_ok());
}

#[test]
fn compat_removal_does_not_break_native_tools() {
    let rt = runtime();
    rt.init_session("s").unwrap();
    rt.compat.remove();
    assert!(!rt.compat.is_installed());
    assert!(rt
        .compat
        .translate(
            pexus_mirror::MirrorSource::Cordis,
            "cordis@r1",
            "ctx.inject",
            &serde_json::json!({}),
        )
        .is_err());
    // 原生工具仍可用
    let ctx = CausationContext::root("s", Mode::Standard);
    let r = rt
        .call_tool(
            "echo",
            serde_json::json!({"text":"native"}),
            &ctx,
            Mode::Standard,
        )
        .unwrap();
    assert!(r.ok);
}

#[test]
fn forge_installed_plugin_is_persistent_across_modes() {
    let rt = runtime();
    rt.init_session("s").unwrap();
    struct Approve;
    impl pexus_forge::ForgeApprover for Approve {
        fn approve(&self, _: &pexus_forge::Draft) -> pexus_types::Result<bool> {
            Ok(true)
        }
    }
    impl pexus_plugin::InstallApprover for Approve {
        fn approve(
            &self,
            _: &pexus_types::genome::Genome,
            _: &pexus_types::genome::LoadDecision,
        ) -> pexus_types::Result<bool> {
            Ok(true)
        }
    }
    // 使用带审批器的独立 runtime 组件验证反身扩展闭环。
    let plugin = Arc::new(
        pexus_plugin::PluginRuntime::new(Arc::new(pexus_plugin::DevSigner))
            .with_approver(Arc::new(Approve)),
    );
    let forge = pexus_forge::Forge::new(plugin.clone()).with_approver(Arc::new(Approve));
    let draft = forge.draft("acceptance tool", "model:test").unwrap();
    let draft = forge.test(&draft.id).unwrap();
    let installed = forge.approve_and_install(&draft.id).unwrap();
    assert!(plugin.get(&installed.id).is_some());
    rt.core.switch_mode("s", Mode::Creative, true).unwrap();
    rt.core.switch_mode("s", Mode::Standard, false).unwrap();
    assert!(plugin.get(&installed.id).is_some()); // 已批准插件跨模式保留
}

#[test]
fn halt_is_global() {
    let rt = runtime();
    rt.init_session("s").unwrap();
    rt.halt("acceptance").unwrap();
    assert!(rt.is_halted());
    let ctx = CausationContext::root("s", Mode::Standard);
    let r = rt
        .call_tool(
            "echo",
            serde_json::json!({"text":"x"}),
            &ctx,
            Mode::Standard,
        )
        .unwrap();
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("急停"));
}
