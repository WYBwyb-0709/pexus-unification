//! 端到端测试：真实 P2P 加密消息 + 本地 Nostr relay 中转 + 降级路径。
//! 不依赖外网；relay 用 tokio-tungstenite 在本地起一个最小 NIP-01 存储转发服务。

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pexus_mesh::{Identity, MeshConfig, MeshNode};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// 最小 NIP-01 relay：收 EVENT 存下并回 OK；收 REQ 回放匹配事件。
async fn spawn_mock_relay(with_replay: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    // 共享事件存储：让先发布、后订阅 / 订阅中发布都能回放（模拟真实 relay）。
    let store: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let store = store.clone();
            // 每个连接独立任务，避免长连接订阅阻塞后续 accept。
            tokio::spawn(async move {
                let ws = match accept_async(stream).await {
                    Ok(w) => w,
                    Err(_) => return,
                };
                let (mut write, mut read) = ws.split();
                while let Some(Ok(msg)) = read.next().await {
                    let text = match msg {
                        WsMessage::Text(t) => t,
                        WsMessage::Close(_) => break,
                        _ => continue,
                    };
                    let arr: Vec<serde_json::Value> = match serde_json::from_str(&text) {
                        Ok(a) => a,
                        Err(_) => continue,
                    };
                    match arr.first().and_then(|v| v.as_str()) {
                        Some("EVENT") => {
                            let event = arr.get(1).cloned().unwrap_or_default();
                            let id = event
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            store.lock().await.push(event);
                            let ok = serde_json::json!(["OK", id, true, ""]);
                            let _ = write.send(WsMessage::Text(ok.to_string())).await;
                        }
                        Some("REQ") if with_replay => {
                            let sub = arr.get(1).and_then(|v| v.as_str()).unwrap_or("");
                            let events = store.lock().await.clone();
                            for event in events {
                                let ev = serde_json::json!(["EVENT", sub, event]);
                                let _ = write.send(WsMessage::Text(ev.to_string())).await;
                            }
                            let eose = serde_json::json!(["EOSE", sub]);
                            let _ = write.send(WsMessage::Text(eose.to_string())).await;
                        }
                        _ => {}
                    }
                }
            });
        }
    });
    format!("ws://{addr}")
}

#[tokio::test]
async fn p2p_encrypted_roundtrip_between_two_nodes() {
    let a = Identity::generate();
    let b = Identity::generate();
    let node_a = Arc::new(MeshNode::new(
        a,
        MeshConfig {
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        },
    ));
    // B 节点真实监听并取自身 npub 作为目标。
    let node_b = Arc::new(MeshNode::new(b, MeshConfig::default()));
    let target = node_b.npub();

    node_b.clone().start().await.unwrap();
    node_a.clone().start().await.unwrap();
    let b_addr = node_b.listen_addr();

    let report = node_a
        .send(&target, "端到端加密消息", Some(&b_addr))
        .await
        .expect("P2P 发送应成功");
    assert_eq!(report.channel, pexus_mesh::Channel::P2p);

    tokio::time::sleep(Duration::from_millis(200)).await;
    let inbox = node_b.messages(None);
    assert_eq!(inbox.len(), 1, "B 应收到 1 条消息");
    assert_eq!(inbox[0].body, "端到端加密消息");
}

#[tokio::test]
async fn nostr_relay_transport_and_fallback() {
    // relay 开启回放，订阅者启动后能收到此前发布的事件。
    let relay_url = spawn_mock_relay(true).await;

    let sender = Identity::generate();
    let receiver = Identity::generate();
    let receiver_npub = receiver.npub();

    // 发送方：P2P 地址不可达时降级到 Nostr，消息存入 relay。
    let node_tx = Arc::new(MeshNode::new(
        sender,
        MeshConfig {
            listen_addr: "127.0.0.1:0".into(),
            relays: vec![relay_url.clone()],
            ..Default::default()
        },
    ));
    node_tx.clone().start().await.unwrap();

    let report = node_tx
        .send(&receiver_npub, "经 relay 转发", Some("127.0.0.1:1"))
        .await
        .expect("应降级到 Nostr 成功");
    assert_eq!(report.channel, pexus_mesh::Channel::Nostr);
    assert!(report.p2p_failed);
    assert_eq!(report.via_relay.as_deref(), Some(relay_url.as_str()));

    // 接收方随后上线订阅，relay 回放此前事件。
    let node_rx = Arc::new(MeshNode::new(
        receiver,
        MeshConfig {
            listen_addr: "127.0.0.1:0".into(),
            relays: vec![relay_url.clone()],
            ..Default::default()
        },
    ));
    node_rx.clone().start().await.unwrap();

    tokio::time::sleep(Duration::from_millis(250)).await;
    let inbox = node_rx.messages(None);
    assert!(
        inbox.iter().any(|m| m.body == "经 relay 转发"),
        "接收方应经 relay 收到消息: {:?}",
        inbox.iter().map(|m| &m.body).collect::<Vec<_>>()
    );
    assert_eq!(
        node_rx.conversations()[0].peer,
        node_tx.identity().public_hex()
    );
}

#[tokio::test]
async fn message_tampering_is_rejected_end_to_end() {
    let a = Identity::generate();
    let b = Identity::generate();
    let node = MeshNode::new(a, MeshConfig::default());
    let mut msg = node.compose(&b.npub(), "original").unwrap();
    msg.body = "tampered".into();
    let rx = Arc::new(MeshNode::new(b, MeshConfig::default()));
    assert!(rx.receive(msg).is_err());
}
