//! MeshNode：统一消息节点。P2P 优先，失败自动降级 Nostr relay；
//! 正文用 ECDH 派生的 AES-GCM 密钥加密，relay 只见密文；维护会话与去重。

use std::collections::VecDeque;
use std::sync::Arc;

use parking_lot::RwLock;
use pexus_types::{PexusError, Result};
use serde::{Deserialize, Serialize};

use crate::identity::{resolve_public_key, Identity};
use crate::message::{decrypt_body, encrypt_body, shared_secret, Channel, MeshMessage};
use crate::nostr::{NostrEvent, NostrRelay};
use crate::p2p::P2pNode;

/// 发送结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryReport {
    pub id: String,
    pub channel: Channel,
    pub via_relay: Option<String>,
    pub p2p_failed: bool,
}

/// 会话记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshConversation {
    pub peer: String,
    pub last_ts: i64,
    pub count: usize,
    pub last_preview: String,
}

/// 节点配置。
#[derive(Debug, Clone)]
pub struct MeshConfig {
    pub listen_addr: String,
    pub relays: Vec<String>,
    /// 是否加密正文（P2P 也加密；Nostr 强制加密）。
    pub encrypt: bool,
}

impl Default for MeshConfig {
    fn default() -> Self {
        Self {
            listen_addr: "127.0.0.1:0".into(),
            relays: Vec::new(),
            encrypt: true,
        }
    }
}

/// 统一消息节点。
pub struct MeshNode {
    identity: Arc<Identity>,
    p2p: Arc<P2pNode>,
    relays: RwLock<Vec<NostrRelay>>,
    config: MeshConfig,
    /// 收件箱（已解密正文）。
    inbox: RwLock<Vec<MeshMessage>>,
    /// 会话索引。
    conversations: RwLock<Vec<MeshConversation>>,
    /// 离线队列（P2P/Nostr 都失败时暂存，重连后重发）。
    pending: RwLock<VecDeque<MeshMessage>>,
    /// 启动时的监听地址。
    bound_addr: RwLock<String>,
    /// 持久化路径（cache/mesh/inbox.json），None 表示纯内存（测试用）。
    store_path: Option<std::path::PathBuf>,
}

#[derive(Serialize, Deserialize, Default)]
struct MeshStore {
    inbox: Vec<MeshMessage>,
    conversations: Vec<MeshConversation>,
}

impl MeshNode {
    pub fn new(identity: Identity, config: MeshConfig) -> Self {
        Self::new_with_store(identity, config, None)
    }

    /// 带持久化构造：从 store_path 加载收件箱与会话，写入时原子落盘。
    /// CLI 为一次性进程，serve 进程收到的消息必须落盘，messages 新进程才能看到。
    pub fn new_with_store(
        identity: Identity,
        config: MeshConfig,
        store_path: Option<std::path::PathBuf>,
    ) -> Self {
        let id = Arc::new(identity);
        let relays = config
            .relays
            .iter()
            .map(|u| NostrRelay::new(u.clone()))
            .collect();
        let mut inbox = Vec::new();
        let mut conversations = Vec::new();
        if let Some(path) = &store_path {
            if let Ok(s) = std::fs::read_to_string(path) {
                if let Ok(store) = serde_json::from_str::<MeshStore>(&s) {
                    inbox = store.inbox;
                    conversations = store.conversations;
                }
            }
        }
        Self {
            p2p: Arc::new(P2pNode::new(id.clone())),
            identity: id,
            relays: RwLock::new(relays),
            config,
            inbox: RwLock::new(inbox),
            conversations: RwLock::new(conversations),
            pending: RwLock::new(VecDeque::new()),
            bound_addr: RwLock::new(String::new()),
            store_path,
        }
    }

    /// 原子落盘收件箱与会话（tmp + rename，避免半写损坏）。
    fn persist(&self) {
        let path = match &self.store_path {
            Some(p) => p,
            None => return,
        };
        let store = MeshStore {
            inbox: self.inbox.read().clone(),
            conversations: self.conversations.read().clone(),
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        let ok = std::fs::File::create(&tmp)
            .ok()
            .and_then(|f| serde_json::to_writer(std::io::BufWriter::new(f), &store).ok());
        if ok.is_some() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, path);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// 从本地 nsec 文件加载身份；不存在则用新身份并落盘（权限 0600）。
    pub fn load_or_create_identity(path: &std::path::Path) -> Result<Identity> {
        if path.exists() {
            let nsec = std::fs::read_to_string(path)
                .map_err(|e| PexusError::Io(format!("读取身份失败: {e}")))?;
            Identity::from_nsec(nsec.trim())
        } else {
            let id = Identity::generate();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| PexusError::Io(format!("创建身份目录失败: {e}")))?;
            }
            std::fs::write(path, id.nsec())
                .map_err(|e| PexusError::Io(format!("写入身份失败: {e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
            Ok(id)
        }
    }

    pub fn npub(&self) -> String {
        self.identity.npub()
    }

    /// 启动 P2P 监听（后台任务）。收到的消息直接验签、解密、入本节点收件箱。
    /// 若配置了 relay，同时启动 Nostr 订阅任务。
    pub async fn start(self: Arc<Self>) -> Result<()> {
        let addr = self
            .p2p
            .clone()
            .serve(&self.config.listen_addr, {
                let node = self.clone();
                move |msg| {
                    if let Err(e) = node.receive(msg) {
                        eprintln!("[pexus-mesh] 入站消息处理失败: {e}");
                    }
                }
            })
            .await?;
        *self.bound_addr.write() = addr;

        // Nostr 订阅：为每个 relay 起一个后台任务。
        let relays = self.relays.read().clone();
        for relay in relays {
            let node = self.clone();
            tokio::spawn(async move {
                let since = chrono::Utc::now().timestamp() - 86400;
                if let Err(e) = relay
                    .subscribe(node.identity.clone(), since, move |msg| {
                        if let Err(e) = node.receive(msg) {
                            eprintln!("[pexus-mesh] Nostr 消息处理失败: {e}");
                        }
                    })
                    .await
                {
                    eprintln!("[pexus-mesh] Nostr 订阅中断: {e}");
                }
            });
        }
        Ok(())
    }

    /// 添加 relay。
    pub fn add_relay(&self, url: String) {
        self.relays.write().push(NostrRelay::new(url));
    }

    pub fn relay_urls(&self) -> Vec<String> {
        self.relays
            .read()
            .iter()
            .map(|r| r.url().to_string())
            .collect()
    }

    pub fn listen_addr(&self) -> String {
        self.bound_addr.read().clone()
    }

    /// 构造一条发往目标的加密消息（不发送）。
    pub fn compose(&self, to: &str, plaintext: &str) -> Result<MeshMessage> {
        let target = resolve_public_key(to)?;
        // 正文始终加密：relay 只转密文，P2P 路也保持端到端机密性。
        let shared = shared_secret(&self.identity, &target)?;
        let body = encrypt_body(&shared, plaintext)?;
        let encrypted = true;
        Ok(MeshMessage::new(
            &self.identity,
            target,
            body,
            encrypted,
            Channel::P2p,
        ))
    }

    /// 发送消息：P2P 直连优先，失败降级 Nostr relay，再失败进离线队列。
    /// peer_addr 为对端 P2P 地址（host:port）；为空时跳过 P2P 直接走 Nostr。
    pub async fn send(
        &self,
        to: &str,
        plaintext: &str,
        peer_addr: Option<&str>,
    ) -> Result<DeliveryReport> {
        let target = resolve_public_key(to)?;
        let shared = shared_secret(&self.identity, &target)?;
        let body = encrypt_body(&shared, plaintext)?;

        // 1) P2P 直连。
        if let Some(addr) = peer_addr {
            let mut msg = MeshMessage::new(
                &self.identity,
                target.clone(),
                body.clone(),
                true,
                Channel::P2p,
            );
            if self.p2p.send(addr, &msg).await.is_ok() {
                msg.channel = Channel::P2p;
                self.record_outgoing(&msg, plaintext);
                return Ok(DeliveryReport {
                    id: msg.id.clone(),
                    channel: Channel::P2p,
                    via_relay: None,
                    p2p_failed: false,
                });
            }
        }

        // 2) Nostr relay 备用。
        let relays = self.relays.read().clone();
        for relay in &relays {
            let msg = MeshMessage::new(
                &self.identity,
                target.clone(),
                body.clone(),
                true,
                Channel::Nostr,
            );
            let ts = msg.ts;
            let event = NostrEvent::encrypted_dm(
                &self.identity,
                &target,
                serde_json::to_string(&msg)
                    .map_err(|_| PexusError::Config("消息序列化失败".into()))?,
                ts,
            );
            if relay.publish(&event).await.is_ok() {
                self.record_outgoing(&msg, plaintext);
                return Ok(DeliveryReport {
                    id: msg.id,
                    channel: Channel::Nostr,
                    via_relay: Some(relay.url().to_string()),
                    p2p_failed: peer_addr.is_some(),
                });
            }
        }

        // 3) 离线队列：两条路都不通，保留密文待重试。
        let msg = MeshMessage::new(&self.identity, target, body, true, Channel::Nostr);
        self.pending.write().push_back(msg.clone());
        Err(PexusError::Io(
            "P2P 与所有 Nostr relay 均不可达，消息已入离线队列".into(),
        ))
    }

    fn record_outgoing(&self, msg: &MeshMessage, plaintext: &str) {
        // 发送方也把明文存进收件箱，UI 才能展示完整对话。
        let mut stored = msg.clone();
        stored.body = plaintext.to_string();
        stored.encrypted = false;
        self.inbox.write().push(stored);
        let mut convs = self.conversations.write();
        if let Some(c) = convs.iter_mut().find(|c| c.peer == msg.to) {
            c.last_ts = msg.ts;
            c.count += 1;
            c.last_preview = truncate(plaintext, 40);
        } else {
            convs.push(MeshConversation {
                peer: msg.to.clone(),
                last_ts: msg.ts,
                count: 1,
                last_preview: truncate(plaintext, 40),
            });
        }
        drop(convs);
        self.persist();
    }

    /// 注入一条收到的消息（由传输层回调）：验签 + 解密 + 去重 + 入收件箱/会话。
    pub fn receive(&self, msg: MeshMessage) -> Result<()> {
        msg.verify()?;
        if !msg.is_for(&self.identity.public_hex()) {
            return Err(PexusError::Policy("消息目标不是本节点".into()));
        }
        if self.inbox.read().iter().any(|m| m.id == msg.id) {
            return Ok(()); // 去重
        }
        let plaintext = if msg.encrypted {
            let shared = shared_secret(&self.identity, &msg.from)?;
            decrypt_body(&shared, &msg.body)?
        } else {
            msg.body.clone()
        };
        let preview = truncate(&plaintext, 40);
        let mut convs = self.conversations.write();
        if let Some(c) = convs.iter_mut().find(|c| c.peer == msg.from) {
            c.last_ts = msg.ts;
            c.count += 1;
            c.last_preview = preview.clone();
        } else {
            convs.push(MeshConversation {
                peer: msg.from.clone(),
                last_ts: msg.ts,
                count: 1,
                last_preview: preview,
            });
        }
        drop(convs);
        // 收件箱存明文供 UI 直接展示（持久化到 cache/mesh/inbox.json，不入因果账本）。
        let mut stored = msg;
        stored.body = plaintext;
        stored.encrypted = false;
        self.inbox.write().push(stored);
        self.persist();
        Ok(())
    }

    /// 收件箱（供 UI 拉取）。
    pub fn messages(&self, peer: Option<&str>) -> Vec<MeshMessage> {
        let inbox = self.inbox.read();
        match peer {
            Some(p) => inbox
                .iter()
                .filter(|m| m.from == p || m.to == p)
                .cloned()
                .collect(),
            None => inbox.clone(),
        }
    }

    pub fn conversations(&self) -> Vec<MeshConversation> {
        let mut list = self.conversations.read().clone();
        list.sort_by(|a, b| b.last_ts.cmp(&a.last_ts));
        list
    }

    pub fn pending_count(&self) -> usize {
        self.pending.read().len()
    }

    pub fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "npub": self.npub(),
            "listen_addr": self.listen_addr(),
            "relays": self.relay_urls(),
            "messages": self.inbox.read().len(),
            "conversations": self.conversations.read().len(),
            "pending": self.pending_count(),
            "p2p_peers": self.p2p.known_peers(),
            "encrypt": self.config.encrypt,
        })
    }

    /// 重试离线队列（对每条消息尝试 P2P 首个已知地址，再遍历 relay）。
    pub async fn flush_pending(&self) -> usize {
        let items: Vec<MeshMessage> = {
            let mut q = self.pending.write();
            q.drain(..).collect()
        };
        let mut sent = 0;
        for msg in items {
            let relays = self.relays.read().clone();
            let mut delivered = false;
            for relay in &relays {
                let event = NostrEvent::encrypted_dm(
                    &self.identity,
                    &msg.to,
                    serde_json::to_string(&msg).unwrap_or_default(),
                    msg.ts,
                );
                if relay.publish(&event).await.is_ok() {
                    delivered = true;
                    sent += 1;
                    break;
                }
            }
            if delivered {
                // 重发成功：解密自己的密文存入会话，UI 才能看到这条离线补发的消息。
                if let Ok(shared) = shared_secret(&self.identity, &msg.to) {
                    if let Ok(plaintext) = decrypt_body(&shared, &msg.body) {
                        self.record_outgoing(&msg, &plaintext);
                    }
                }
            } else {
                // 仍不可达：重新入队（用本条的 delivered 判定，不能用累计 sent）。
                self.pending.write().push_back(msg);
            }
        }
        sent
    }
}

fn truncate(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        s.to_string()
    } else {
        let prefix: String = chars[..max].iter().collect();
        format!("{prefix}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn compose_and_receive_roundtrip() {
        let a = Identity::generate();
        let b = Identity::generate();
        let node_a = MeshNode::new(a, MeshConfig::default());
        let node_b = MeshNode::new(b, MeshConfig::default());
        let msg = node_a.compose(&node_b.npub(), "你好，mesh").unwrap();
        // compose 用 P2p 通道标记，但正文已加密；receive 解密不依赖通道字段。
        node_b.receive(msg).unwrap();
        let inbox = node_b.messages(None);
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].body, "你好，mesh");
        assert_eq!(node_b.conversations().len(), 1);
    }

    #[tokio::test]
    async fn duplicate_is_deduped() {
        let a = Identity::generate();
        let b = Identity::generate();
        let node_a = MeshNode::new(a, MeshConfig::default());
        let node_b = MeshNode::new(b, MeshConfig::default());
        let msg = node_a.compose(&node_b.npub(), "hello").unwrap();
        node_b.receive(msg.clone()).unwrap();
        node_b.receive(msg).unwrap();
        assert_eq!(node_b.messages(None).len(), 1);
    }

    #[tokio::test]
    async fn inbox_persists_across_instances() {
        let dir = std::env::temp_dir().join(format!("px-mesh-test-{}", uuid::Uuid::new_v4()));
        let store = dir.join("inbox.json");
        let a = MeshNode::load_or_create_identity(&dir.join("nsec")).unwrap();
        let b = Identity::generate();
        let node_a =
            MeshNode::new_with_store(a.clone(), MeshConfig::default(), Some(store.clone()));
        let msg = node_a.compose(&b.npub(), "持久消息").unwrap();
        let rx = MeshNode::new_with_store(b, MeshConfig::default(), Some(store.clone()));
        rx.receive(msg).unwrap();
        // 新实例从磁盘加载，应看到同一条消息（inbox 存明文，加载不依赖身份）。
        let loaded = MeshNode::new_with_store(a, MeshConfig::default(), Some(store.clone()));
        assert!(loaded.messages(None).iter().any(|m| m.body == "持久消息"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn send_without_channels_queues_offline() {
        let a = Identity::generate();
        let b = Identity::generate();
        let node = MeshNode::new(a, MeshConfig::default());
        let result = node.send(&b.npub(), "offline", None).await;
        assert!(result.is_err());
        assert_eq!(node.pending_count(), 1);
    }
}
