//! 端到端测试：真实 P2P 加密消息 + 本地 Nostr relay 中转 + 降级路径。
//! 不依赖外网；relay 用 tokio-tungstenite 在本地起一个最小 NIP-01 存储转发服务。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pexus_mesh::{Channel, Identity, MeshConfig, MeshMessage, MeshNode, NostrEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

// ===== 可靠性回归测试 =====

/// 捕获 EVENT 的 relay；每条 EVENT 延迟 delay 后才回 OK，便于观察发送途中的队列状态。
async fn spawn_capture_relay(
    delay: Duration,
) -> (String, Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let events = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let out = events.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let events = events.clone();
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
                            events.lock().await.push(event);
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                            let ok = serde_json::json!(["OK", id, true, ""]);
                            let _ = write.send(WsMessage::Text(ok.to_string())).await;
                        }
                        Some("REQ") => {
                            let sub = arr.get(1).and_then(|v| v.as_str()).unwrap_or("");
                            let snapshot = events.lock().await.clone();
                            for event in snapshot {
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
    (format!("ws://{addr}"), out)
}

/// 第一条连接收到 REQ 后立刻断线，后续连接正常回放（验证订阅重连）。
async fn spawn_reconnect_relay() -> (
    String,
    Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
    Arc<AtomicUsize>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let events = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let connects = Arc::new(AtomicUsize::new(0));
    let out = (events.clone(), connects.clone());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let n = connects.fetch_add(1, Ordering::SeqCst) + 1;
            let events = events.clone();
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
                            events.lock().await.push(event);
                            let ok = serde_json::json!(["OK", id, true, ""]);
                            let _ = write.send(WsMessage::Text(ok.to_string())).await;
                        }
                        Some("REQ") => {
                            let sub = arr.get(1).and_then(|v| v.as_str()).unwrap_or("");
                            if n == 1 {
                                // 首连故意断线，模拟 relay 掉线。
                                let eose = serde_json::json!(["EOSE", sub]);
                                let _ = write.send(WsMessage::Text(eose.to_string())).await;
                                break;
                            }
                            let snapshot = events.lock().await.clone();
                            for event in snapshot {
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
    (format!("ws://{addr}"), out.0, out.1)
}

/// 假 P2P 对端：握手后读取消息帧，但故意不回 Ack（模拟 Ack 丢失）。
async fn spawn_ackless_p2p_peer(
    peer_pubkey: &str,
) -> (String, Arc<tokio::sync::Mutex<Option<MeshMessage>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let captured = Arc::new(tokio::sync::Mutex::new(None));
    let out = captured.clone();
    let pubkey = peer_pubkey.to_string();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut len = [0u8; 4];
            if stream.read_exact(&mut len).await.is_err() {
                return;
            }
            let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
            if stream.read_exact(&mut buf).await.is_err() {
                return;
            }
            let hello = serde_json::json!({ "t": "hello", "pubkey": pubkey });
            let bytes = serde_json::to_vec(&hello).unwrap();
            if stream
                .write_all(&(bytes.len() as u32).to_be_bytes())
                .await
                .is_err()
            {
                return;
            }
            if stream.write_all(&bytes).await.is_err() {
                return;
            }
            let _ = stream.flush().await;
            if stream.read_exact(&mut len).await.is_err() {
                return;
            }
            let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
            if stream.read_exact(&mut buf).await.is_err() {
                return;
            }
            if let Ok(msg) = serde_json::from_slice::<MeshMessage>(&buf) {
                *captured.lock().await = Some(msg);
            }
            // 延迟关闭，制造 P2P 已送达但 Ack 丢失的窗口。
            tokio::time::sleep(Duration::from_millis(80)).await;
            drop(stream);
        }
    });
    (addr, out)
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("px-mesh-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 问题 1：离线队列必须进 MeshStore，重启后恢复。
#[tokio::test]
async fn offline_queue_persists_across_restart() {
    let dir = temp_dir("pending");
    let store = dir.join("inbox.json");
    let a = Identity::generate();
    let b = Identity::generate();
    {
        let node = MeshNode::new_with_store(a.clone(), MeshConfig::default(), Some(store.clone()));
        assert!(node.send(&b.npub(), "offline-1", None).await.is_err());
        assert_eq!(node.pending_count(), 1);
    }
    let loaded = MeshNode::new_with_store(a, MeshConfig::default(), Some(store));
    assert_eq!(loaded.pending_count(), 1, "重启后离线队列应恢复");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 问题 2：flush 期间消息不能先被 drain；relay 未确认前必须仍在队列中。
#[tokio::test]
async fn flush_keeps_pending_until_relay_confirms() {
    let (relay_url, events) = spawn_capture_relay(Duration::from_millis(400)).await;
    let a = Identity::generate();
    let b = Identity::generate();
    // 先在没有 relay 时制造离线消息，再添加 relay 供 flush 使用。
    let node = Arc::new(MeshNode::new(a, MeshConfig::default()));
    assert!(node.send(&b.npub(), "m1", None).await.is_err());
    assert!(node.send(&b.npub(), "m2", None).await.is_err());
    assert_eq!(node.pending_count(), 2);
    node.add_relay(relay_url);

    let n = node.clone();
    let handle = tokio::spawn(async move { n.flush_pending().await });
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        node.pending_count(),
        2,
        "relay 尚未 OK 时消息不能从队列移除，否则中途崩溃会永久丢失"
    );
    assert_eq!(handle.await.unwrap(), 2);
    assert_eq!(node.pending_count(), 0);
    assert_eq!(events.lock().await.len(), 2);
}

/// 问题 3：并发 receive 触发并发 persist，落盘文件不能损坏/丢消息。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_receives_persist_all_messages() {
    let dir = temp_dir("concurrent");
    let store = dir.join("inbox.json");
    let a = Identity::generate();
    let b = Identity::generate();
    let sender = MeshNode::new(a, MeshConfig::default());
    let node = Arc::new(MeshNode::new_with_store(
        b,
        MeshConfig::default(),
        Some(store.clone()),
    ));
    let barrier = Arc::new(tokio::sync::Barrier::new(16));
    let mut handles = Vec::new();
    for i in 0..16 {
        let msg = sender
            .compose(&node.npub(), &format!("concurrent-{i}"))
            .unwrap();
        let node = node.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            node.receive(msg).unwrap();
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    drop(node);

    let loaded = MeshNode::new_with_store(
        Identity::generate(),
        MeshConfig::default(),
        Some(store.clone()),
    );
    let inbox = loaded.messages(None);
    assert_eq!(inbox.len(), 16, "并发写入后磁盘上的消息不能丢失");
    for i in 0..16 {
        assert!(inbox.iter().any(|m| m.body == format!("concurrent-{i}")));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 问题 4：私钥与 store 文件权限必须是 0600（原子创建，无 0644 窗口）。
#[test]
fn identity_and_store_files_are_0600() {
    let dir = temp_dir("perm");
    let nsec = dir.join("nsec");
    MeshNode::load_or_create_identity(&nsec).unwrap();
    let store = dir.join("inbox.json");
    let a = Identity::generate();
    let b = Identity::generate();
    let node = MeshNode::new_with_store(a, MeshConfig::default(), Some(store.clone()));
    let rx = MeshNode::new_with_store(b, MeshConfig::default(), Some(store.clone()));
    let msg = node.compose(&rx.npub(), "perm").unwrap();
    rx.receive(msg).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&nsec).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 问题 5：P2P + Nostr 并发收到同一消息只能入库一次。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_receive_same_message_is_deduped() {
    let a = Identity::generate();
    let b = Identity::generate();
    let msg = MeshNode::new(a, MeshConfig::default())
        .compose(&b.npub(), "dedup")
        .unwrap();
    let node = Arc::new(MeshNode::new(b, MeshConfig::default()));
    let barrier = Arc::new(tokio::sync::Barrier::new(8));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let node = node.clone();
        let msg = msg.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            node.receive(msg).unwrap();
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(node.messages(None).len(), 1, "并发收同一条消息必须去重");
}

/// 问题 6：P2P 已送达但 Ack 丢失时降级 Nostr，必须复用同一消息 ID。
#[tokio::test]
async fn ack_loss_fallback_reuses_message_id() {
    let (relay_url, events) = spawn_capture_relay(Duration::ZERO).await;
    let sender = Identity::generate();
    let receiver = Identity::generate();
    let (p2p_addr, captured) = spawn_ackless_p2p_peer(&receiver.public_hex()).await;
    let node = Arc::new(MeshNode::new(
        sender,
        MeshConfig {
            relays: vec![relay_url],
            ..Default::default()
        },
    ));
    let report = node
        .send(&receiver.npub(), "ack-lost", Some(&p2p_addr))
        .await
        .unwrap();
    assert_eq!(report.channel, Channel::Nostr);
    assert!(report.p2p_failed);

    let p2p_msg = captured.lock().await.clone().expect("P2P 应收到消息帧");
    let ev = events.lock().await.first().cloned().unwrap();
    let content = ev["content"].as_str().unwrap();
    let nostr_msg: MeshMessage = serde_json::from_str(content).unwrap();
    assert_eq!(
        p2p_msg.id, nostr_msg.id,
        "P2P 与 Nostr 降级必须复用同一条消息（ID 相同）"
    );
}

/// 问题 7：flush 必须先试已知 P2P 对端，而不是只遍历 relay。
#[tokio::test]
async fn flush_pending_tries_p2p_first() {
    let a = Identity::generate();
    let b = Identity::generate();
    let node_b = Arc::new(MeshNode::new(b, MeshConfig::default()));
    node_b.clone().start().await.unwrap();
    let b_addr = node_b.listen_addr();
    // 完全不配置 relay。
    let node_a = Arc::new(MeshNode::new(a, MeshConfig::default()));

    // 先用 P2P 建立路由表。
    node_a
        .send(&node_b.npub(), "warm", Some(&b_addr))
        .await
        .unwrap();
    // 再制造一条离线消息。
    assert!(node_a
        .send(&node_b.npub(), "offline-via-p2p", None)
        .await
        .is_err());
    assert_eq!(node_a.pending_count(), 1);

    assert_eq!(node_a.flush_pending().await, 1, "有已知 P2P 对端时应走 P2P");
    assert_eq!(node_a.pending_count(), 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(node_b
        .messages(None)
        .iter()
        .any(|m| m.body == "offline-via-p2p"));
}

/// 问题 9：add_relay 动态添加 relay 后必须立刻启动订阅任务。
#[tokio::test]
async fn add_relay_starts_subscription() {
    let (relay_url, _events) = spawn_capture_relay(Duration::ZERO).await;
    let sender = Identity::generate();
    let receiver = Identity::generate();
    let tx = Arc::new(MeshNode::new(
        sender,
        MeshConfig {
            relays: vec![relay_url.clone()],
            ..Default::default()
        },
    ));
    let rx = Arc::new(MeshNode::new(receiver, MeshConfig::default()));
    rx.clone().start().await.unwrap();

    // 先发布消息，接收方之后才添加 relay。
    tx.send(&rx.npub(), "added-relay", Some("127.0.0.1:1"))
        .await
        .unwrap();
    rx.add_relay(relay_url);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        rx.messages(None).iter().any(|m| m.body == "added-relay"),
        "新增 relay 后应能收到该 relay 上的消息"
    );
}

/// 问题 9：relay 断线后订阅应自动重连（退避 5s）。
#[tokio::test]
async fn nostr_subscription_reconnects_after_disconnect() {
    let (relay_url, _events, connects) = spawn_reconnect_relay().await;
    let sender = Identity::generate();
    let receiver = Identity::generate();
    let tx = Arc::new(MeshNode::new(
        sender,
        MeshConfig {
            relays: vec![relay_url.clone()],
            ..Default::default()
        },
    ));
    let rx = Arc::new(MeshNode::new(
        receiver,
        MeshConfig {
            relays: vec![relay_url],
            ..Default::default()
        },
    ));
    rx.clone().start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(connects.load(Ordering::SeqCst), 1, "首连应已建立");

    // 订阅断线期间发布消息；只有重连后才能收到回放。
    tx.send(&rx.npub(), "after-reconnect", Some("127.0.0.1:1"))
        .await
        .unwrap();
    for _ in 0..40 {
        if rx
            .messages(None)
            .iter()
            .any(|m| m.body == "after-reconnect")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        rx.messages(None)
            .iter()
            .any(|m| m.body == "after-reconnect"),
        "relay 断线后订阅应重连并回放消息"
    );
    assert!(connects.load(Ordering::SeqCst) >= 2, "应至少重连一次");
}

/// 问题 11：Nostr created_at 必须是秒（MeshMessage.ts 为毫秒）。
#[test]
fn nostr_created_at_is_seconds() {
    let a = Identity::generate();
    let b = Identity::generate();
    let event = NostrEvent::encrypted_dm(&a, &b.public_hex(), "cipher".into(), 1_700_000_000_123);
    assert_eq!(event.created_at, 1_700_000_000);
    assert!(event.verify().is_ok());
}
