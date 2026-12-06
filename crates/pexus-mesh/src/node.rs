//! MeshNode：统一消息节点。P2P 优先，失败自动降级 Nostr relay；
//! 正文用 ECDH 派生的 AES-GCM 密钥加密，relay 只见密文；维护会话与去重。

use std::collections::VecDeque;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use pexus_types::{PexusError, Result};
use serde::{Deserialize, Serialize};

use crate::identity::{resolve_public_key, Identity};
use crate::message::{decrypt_body, encrypt_body, shared_secret, Channel, MeshMessage};
use crate::nostr::{NostrEvent, NostrRelay};
use crate::p2p::P2pNode;

/// [v0.5.0] 接收消息允许的最大时间戳偏差（5 分钟），超出视为重放并拒绝。
const MAX_MSG_SKEW_MS: i64 = 5 * 60 * 1000;

/// [v0.5.0] 消息时间戳是否在允许窗口内（防重放）。
fn is_fresh(ts: i64, now_ms: i64) -> bool {
    let skew = now_ms.saturating_sub(ts).max(ts.saturating_sub(now_ms));
    skew <= MAX_MSG_SKEW_MS
}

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

/// [v0.13.0 High] 收件箱容量上限：超限淘汰最旧消息（FIFO）。
/// 防止持续收消息导致内存与 inbox.json 无界增长。
const MAX_MESSAGES: usize = 10_000;

/// [v0.15.0 Medium] 独立去重集合：去重不得依赖 inbox 本身——消息被容量
/// 淘汰后，新鲜度窗口内的重放（relay 补投/重连）不得重复入库。
/// 有界（FIFO 淘汰），跨重启持久化。
const MAX_SEEN_IDS: usize = 20_000;

#[derive(Default)]
struct SeenIds {
    set: std::collections::HashSet<String>,
    order: std::collections::VecDeque<String>,
}

impl SeenIds {
    /// 返回 true 表示该 id 之前已见过（重复）。
    fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }

    fn insert(&mut self, id: String) {
        if self.set.insert(id.clone()) {
            self.order.push_back(id);
            while self.order.len() > MAX_SEEN_IDS {
                if let Some(old) = self.order.pop_front() {
                    self.set.remove(&old);
                }
            }
        }
    }

    fn from_list(list: Vec<String>) -> Self {
        let mut s = SeenIds::default();
        for id in list {
            s.insert(id);
        }
        s
    }

    fn to_list(&self) -> Vec<String> {
        self.order.iter().cloned().collect()
    }
}

/// [v0.14.0 Medium] 会话索引容量上限：恶意 relay 持续推送不同新公钥，
/// 每个新 from 建一条会话，与 inbox 一起无界增长。
const MAX_CONVERSATIONS: usize = 1_000;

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
    /// [v0.15.0] 独立去重集合（有界、持久化）。
    seen: RwLock<SeenIds>,
    /// 启动时的监听地址。
    bound_addr: RwLock<String>,
    /// 持久化路径（cache/mesh/inbox.json），None 表示纯内存（测试用）。
    store_path: Option<std::path::PathBuf>,
    /// 串行化落盘，避免并发 persist 互相截断临时文件。
    persist_lock: Mutex<()>,
}

#[derive(Serialize, Deserialize, Default)]
struct MeshStore {
    inbox: Vec<MeshMessage>,
    conversations: Vec<MeshConversation>,
    /// v0.2.0 及以前的 store 没有该字段，加载时按空队列兼容。
    #[serde(default)]
    pending: VecDeque<MeshMessage>,
    /// [v0.15.0] 去重 id 快照（FIFO 序），重启后重放防护仍生效。
    #[serde(default)]
    seen: Vec<String>,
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
        let mut pending = VecDeque::new();
        let mut seen = SeenIds::default();
        if let Some(path) = &store_path {
            if let Ok(s) = std::fs::read_to_string(path) {
                match serde_json::from_str::<MeshStore>(&s) {
                    Ok(store) => {
                        inbox = store.inbox;
                        conversations = store.conversations;
                        pending = store.pending;
                        seen = SeenIds::from_list(store.seen);
                    }
                    Err(e) => {
                        // [v0.15.0 High] 坏文件备份保留（磁盘满/旧版非原子写的
                        // 半截文件），不得静默清空后被下次 persist 直接覆盖。
                        let bak = path.with_extension("json.corrupt.bak");
                        match std::fs::rename(path, &bak) {
                            Ok(()) => eprintln!(
                                "[pexus-mesh] store 损坏（{e}），已备份到 {}，从空载入",
                                bak.display()
                            ),
                            Err(re) => {
                                eprintln!("[pexus-mesh] store 损坏（{e}）且备份失败（{re}）")
                            }
                        }
                    }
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
            pending: RwLock::new(pending),
            seen: RwLock::new(seen),
            bound_addr: RwLock::new(String::new()),
            store_path,
            persist_lock: Mutex::new(()),
        }
    }

    /// 原子落盘收件箱、会话与离线队列。
    /// 串行化 + 唯一 tmp + 0600 原子创建 + sync_all 后 rename，避免并发写坏文件与权限窗口。
    fn persist(&self) {
        let path = match &self.store_path {
            Some(p) => p,
            None => return,
        };
        let _guard = self.persist_lock.lock();
        // [v0.15.0 Low] 单一致快照：同时持有全部读锁，避免并发 receive
        // 写出「会话已更新但消息未入 inbox」的撕裂快照。
        let store = {
            let inbox = self.inbox.read();
            let conversations = self.conversations.read();
            let pending = self.pending.read();
            let seen = self.seen.read();
            MeshStore {
                inbox: inbox.clone(),
                conversations: conversations.clone(),
                pending: pending.clone(),
                seen: seen.to_list(),
            }
        };
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("[pexus-mesh] 创建持久化目录失败: {e}");
                return;
            }
        }
        let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> std::io::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp)?;
            {
                let mut writer = std::io::BufWriter::new(&mut file);
                serde_json::to_writer(&mut writer, &store)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                writer.flush()?;
            }
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, path)
        })();
        if let Err(e) = result {
            eprintln!("[pexus-mesh] 持久化失败: {e}");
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
            // 以 0600 原子创建，避免先 0644 写入再 chmod 的权限窗口。
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            opts.open(path)
                .and_then(|mut f| f.write_all(id.nsec().as_bytes()))
                .map_err(|e| PexusError::Io(format!("写入身份失败: {e}")))?;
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

        // Nostr 订阅：为每个 relay 起一个常驻后台任务（断线自动重连）。
        let relays = self.relays.read().clone();
        for relay in relays {
            let node = self.clone();
            tokio::spawn(async move {
                node.subscribe_relay(relay).await;
            });
        }
        Ok(())
    }

    /// 单个 relay 的订阅任务：断线后按 5s 退避重连，永不退出。
    async fn subscribe_relay(self: Arc<Self>, relay: NostrRelay) {
        const BACKOFF: Duration = Duration::from_secs(5);
        let since = chrono::Utc::now().timestamp() - 86400;
        loop {
            let identity = self.identity.clone();
            let node = self.clone();
            if let Err(e) = relay
                .subscribe(identity, since, move |msg| {
                    if let Err(e) = node.receive(msg) {
                        eprintln!("[pexus-mesh] Nostr 消息处理失败: {e}");
                    }
                })
                .await
            {
                eprintln!("[pexus-mesh] Nostr 订阅中断: {e}");
            }
            tokio::time::sleep(BACKOFF).await;
        }
    }

    /// 添加 relay；若在 tokio runtime 中则立即启动订阅任务。
    /// CLI 同步上下文没有 runtime，此时不 spawn，下次 start() 会统一订阅。
    pub fn add_relay(self: &Arc<Self>, url: String) {
        let relay = NostrRelay::new(url);
        self.relays.write().push(relay.clone());
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let node = self.clone();
            handle.spawn(async move {
                node.subscribe_relay(relay).await;
            });
        }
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
        // 只构造一条消息：P2P 与 Nostr 降级复用同一 ID。
        // P2P 即使已送达但 Ack 丢失，接收端也能按 ID 去重，避免重复投递。
        let mut msg = MeshMessage::new(&self.identity, target, body, true, Channel::P2p);

        // 1) P2P 直连。
        if let Some(addr) = peer_addr {
            if self.p2p.send(addr, &msg).await.is_ok() {
                self.record_outgoing(&msg, plaintext);
                return Ok(DeliveryReport {
                    id: msg.id,
                    channel: Channel::P2p,
                    via_relay: None,
                    p2p_failed: false,
                });
            }
        }

        // 2) Nostr relay 备用：通道字段可变，但 id 保持不变。
        msg.channel = Channel::Nostr;
        let relays = self.relays.read().clone();
        for relay in &relays {
            let event = NostrEvent::encrypted_dm(
                &self.identity,
                &msg.to,
                serde_json::to_string(&msg)
                    .map_err(|_| PexusError::Config("消息序列化失败".into()))?,
                msg.ts,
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
        self.enqueue_pending(msg);
        Err(PexusError::Io(
            "P2P 与所有 Nostr relay 均不可达，消息已入离线队列".into(),
        ))
    }

    /// 入离线队列并立即落盘，防止进程重启丢失。
    fn enqueue_pending(&self, msg: MeshMessage) {
        let mut pending = self.pending.write();
        pending.push_back(msg);
        // [v0.13.0] 离线队列有界：超限丢弃最旧待发消息（新消息优先）。
        let excess = pending.len().saturating_sub(MAX_MESSAGES);
        if excess > 0 {
            pending.drain(0..excess);
        }
        drop(pending);
        self.persist();
    }

    fn record_outgoing(&self, msg: &MeshMessage, plaintext: &str) {
        // 发送方也把明文存进收件箱，UI 才能展示完整对话。
        let mut stored = msg.clone();
        stored.body = plaintext.to_string();
        stored.encrypted = false;
        {
            let mut inbox = self.inbox.write();
            inbox.push(stored);
            let excess = inbox.len().saturating_sub(MAX_MESSAGES);
            if excess > 0 {
                inbox.drain(0..excess);
            }
        }
        let mut convs = self.conversations.write();
        if let Some(c) = convs.iter_mut().find(|c| c.peer == msg.to) {
            c.last_ts = c.last_ts.max(msg.ts);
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
        // [v0.14.0] 会话索引有界：淘汰最旧会话（按 last_ts）。
        let excess = convs.len().saturating_sub(MAX_CONVERSATIONS);
        if excess > 0 {
            let mut oldest: Vec<(i64, String)> =
                convs.iter().map(|c| (c.last_ts, c.peer.clone())).collect();
            oldest.sort_unstable();
            for (_, peer) in oldest.into_iter().take(excess) {
                convs.retain(|c| c.peer != peer);
            }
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
        // [v0.5.0 Medium] 新鲜度校验：拒绝时间戳偏离当前时间过大的消息，
        // 防止恶意/失效 relay 重放旧消息在新设备/清空存储后被当作新消息入库。
        if !is_fresh(msg.ts, chrono::Utc::now().timestamp_millis()) {
            return Err(PexusError::Policy(
                "消息时间戳超出允许窗口（疑似重放）".into(),
            ));
        }
        // 去重检查与插入必须在同一写锁内，否则 P2P/Nostr 并发收到同一消息会重复入库。
        let mut inbox = self.inbox.write();
        if inbox.iter().any(|m| m.id == msg.id) {
            return Ok(());
        }
        // [v0.15.0 Medium] 独立去重集合：消息被容量淘汰后，新鲜度窗口内
        // 的重放不得重复入库（去重不得依赖 inbox 本身）。
        if self.seen.read().contains(&msg.id) {
            return Ok(());
        }
        let plaintext = if msg.encrypted {
            let shared = shared_secret(&self.identity, &msg.from)?;
            decrypt_body(&shared, &msg.body)?
        } else {
            msg.body.clone()
        };
        let preview = truncate(&plaintext, 40);
        {
            let mut convs = self.conversations.write();
            if let Some(c) = convs.iter_mut().find(|c| c.peer == msg.from) {
                c.last_ts = c.last_ts.max(msg.ts);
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
            // [v0.14.0] 会话索引有界：淘汰最旧会话。
            let excess = convs.len().saturating_sub(MAX_CONVERSATIONS);
            if excess > 0 {
                let mut oldest: Vec<(i64, String)> =
                    convs.iter().map(|c| (c.last_ts, c.peer.clone())).collect();
                oldest.sort_unstable();
                for (_, peer) in oldest.into_iter().take(excess) {
                    convs.retain(|c| c.peer != peer);
                }
            }
        }
        // 收件箱存明文供 UI 直接展示（持久化到 cache/mesh/inbox.json，不入因果账本）。
        let mut stored = msg;
        stored.body = plaintext;
        stored.encrypted = false;
        // [v0.15.0] 登记独立去重集合（持久化、有界）。
        self.seen.write().insert(stored.id.clone());
        inbox.push(stored);
        // [v0.13.0] 有界化：超限淘汰最旧消息，保持最近 MAX_MESSAGES 条。
        let excess = inbox.len().saturating_sub(MAX_MESSAGES);
        if excess > 0 {
            inbox.drain(0..excess);
        }
        drop(inbox);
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

    /// 重试离线队列：逐条处理，先试已知 P2P 对端，失败再试 relay。
    /// 消息在确认送达前始终留在队列（及磁盘）中，崩溃后不会永久丢失。
    pub async fn flush_pending(&self) -> usize {
        let total = self.pending.read().len();
        let mut sent = 0;
        for _ in 0..total {
            // 只瞄队首，不 drain：未确认前消息仍在队列中。
            let msg = match self.pending.read().front().cloned() {
                Some(m) => m,
                None => break,
            };
            let mut delivered = false;

            // 1) P2P 优先：只尝试与接收方匹配的已知对端。
            if let Some(addr) = self.p2p.peer_addr_for(&msg.to) {
                if self.p2p.send(&addr, &msg).await.is_ok() {
                    delivered = true;
                }
            }
            // 2) relay 备用。
            if !delivered {
                let relays = self.relays.read().clone();
                for relay in &relays {
                    let event = NostrEvent::encrypted_dm(
                        &self.identity,
                        &msg.to,
                        serde_json::to_string(&msg).unwrap_or_default(),
                        msg.ts,
                    );
                    if relay.publish(&event).await.is_ok() {
                        delivered = true;
                        break;
                    }
                }
            }

            if delivered {
                // [v0.5.0 Medium] 只有「确实由本 flush 出队」的那次才入库/计数。
                // 并发 flush 时多个任务会拿到同一队首并发送成功，若都 record_outgoing
                // 会造成同 id 消息重复入库、会话计数与 sent 虚报。
                let dequeued = {
                    let mut q = self.pending.write();
                    if q.front().map(|m| m.id.as_str()) == Some(msg.id.as_str()) {
                        q.pop_front();
                        true
                    } else {
                        false // 已被另一个 flush 出队，跳过入库
                    }
                };
                self.persist();
                if dequeued {
                    // 解密自己的密文存入会话，UI 才能看到这条离线补发的消息。
                    if let Ok(shared) = shared_secret(&self.identity, &msg.to) {
                        if let Ok(plaintext) = decrypt_body(&shared, &msg.body) {
                            self.record_outgoing(&msg, &plaintext);
                        }
                    }
                    sent += 1;
                }
            } else {
                // [v0.15.0 Medium] 失败轮转到队尾：队首对端长期不可达时
                // 不得饿死发往其他可达对端的消息。
                let mut q = self.pending.write();
                if q.front().map(|m| m.id.as_str()) == Some(msg.id.as_str()) {
                    if let Some(m) = q.pop_front() {
                        q.push_back(m);
                    }
                }
                drop(q);
                self.persist();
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

    /// [v0.5.0 Medium] 新鲜度窗口：当前/近期消息通过，过期或未来消息拒绝。
    #[test]
    fn message_freshness_window() {
        let now = chrono::Utc::now().timestamp_millis();
        assert!(is_fresh(now, now));
        assert!(is_fresh(now - 60_000, now));
        assert!(!is_fresh(now - MAX_MSG_SKEW_MS - 1, now));
        assert!(!is_fresh(now + MAX_MSG_SKEW_MS + 1, now));
    }

    /// [v0.13.0 High] inbox 无容量上限：持续收消息会让内存与 inbox.json 无限增长。
    #[tokio::test]
    async fn inbox_is_bounded() {
        let a = Identity::generate();
        let b = Identity::generate();
        let node_b = MeshNode::new(b, MeshConfig::default());
        let sender = MeshNode::new(a, MeshConfig::default());
        for i in 0..(MAX_MESSAGES + 10) {
            let msg = sender.compose(&node_b.npub(), &format!("msg-{i}")).unwrap();
            node_b.receive(msg).unwrap();
        }
        assert!(
            node_b.messages(None).len() <= MAX_MESSAGES,
            "收件箱必须有容量上限"
        );
    }

    /// [v0.14.0 Medium] conversations 无容量上限（上一轮只修了 inbox）：
    /// 恶意 relay 推不同新公钥的合法消息，每个新 from 建一条会话，
    /// 内存与 inbox.json 无限增长。
    #[tokio::test]
    async fn conversations_are_bounded() {
        let a = Identity::generate();
        let b = Identity::generate();
        let node_b = MeshNode::new(b, MeshConfig::default());
        let sender = MeshNode::new(a, MeshConfig::default());
        for i in 0..(MAX_CONVERSATIONS + 10) {
            let msg = sender
                .compose(&node_b.npub(), &format!("conv-{i}"))
                .unwrap();
            node_b.receive(msg).unwrap();
        }
        assert!(
            node_b.conversations().len() <= MAX_CONVERSATIONS,
            "会话索引必须有容量上限"
        );
    }

    /// [v0.15.0 High] restore 遇畸形 JSON 静默清空全部数据，且下次 persist
    /// 直接覆盖原文件——磁盘满留下的半截文件会毁掉全部历史。
    /// 修复：加载失败时把坏文件重命名为 .corrupt.bak 保留证据。
    #[tokio::test]
    async fn corrupt_store_is_backed_up_not_discarded() {
        let dir = std::env::temp_dir().join(format!("px-mesh-{}", pexus_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mesh.json");
        std::fs::write(&path, "{corrupt-half-written").unwrap();
        let _node = MeshNode::new_with_store(
            Identity::generate(),
            MeshConfig::default(),
            Some(path.clone()),
        );
        let bak = dir.join("mesh.json.corrupt.bak");
        assert!(bak.exists(), "畸形 store 文件必须备份保留，不得静默丢弃");
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            "{corrupt-half-written"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// [v0.15.0 Medium] flush_pending 队首阻塞：失败消息永远占据队首，
    /// 后面发往可达对端的消息饿死。修复：失败轮转到队尾。
    /// 用真实 P2P 监听观测「m2 被投递成功」——旧实现下 m2 永远轮不到。
    #[tokio::test]
    async fn flush_pending_rotates_failed_head() {
        let a = Identity::generate();
        let b = Identity::generate();
        let node_a = MeshNode::new(a, MeshConfig::default());
        let node_b = Arc::new(MeshNode::new(b, MeshConfig::default()));
        node_b.clone().start().await.unwrap();
        let addr = node_b.listen_addr();
        // 预热：P2P 成功一次，node_a 路由表登记 node_b。
        node_a
            .send(&node_b.npub(), "warmup", Some(&addr))
            .await
            .unwrap();
        let unreachable = Identity::generate();
        let m1 = node_a.compose(&unreachable.npub(), "m1").unwrap();
        let m2 = node_a.compose(&node_b.npub(), "m2").unwrap();
        let id1 = m1.id.clone();
        node_a.enqueue_pending(m1);
        node_a.enqueue_pending(m2);
        let sent = node_a.flush_pending().await;
        assert_eq!(sent, 1, "可达对端的消息必须投递成功");
        let q = node_a.pending.read();
        assert_eq!(q.len(), 1, "不可达消息保留在队列");
        assert_eq!(q.front().unwrap().id, id1);
        drop(q);
        assert!(
            node_b.messages(None).len() >= 2,
            "warmup 与 m2 都应到达 node_b"
        );
    }

    /// [v0.15.0 Medium] 去重集合就是 inbox 本身：消息被容量淘汰后，
    /// 新鲜度窗口内的重放（relay 补投/重连）会重复入库。
    /// 修复：独立的有界去重集合（持久化）。
    #[tokio::test]
    async fn seen_ids_survive_inbox_eviction() {
        let a = Identity::generate();
        let b = Identity::generate();
        let node_a = MeshNode::new(a, MeshConfig::default());
        let node_b = MeshNode::new(b, MeshConfig::default());
        let msg = node_a.compose(&node_b.npub(), "hello").unwrap();
        node_b.receive(msg.clone()).unwrap();
        node_b.receive(msg.clone()).unwrap();
        assert_eq!(node_b.messages(None).len(), 1);
        // 模拟容量淘汰：inbox 清空但去重集合仍持有该 id。
        node_b.inbox.write().clear();
        node_b.receive(msg).unwrap();
        assert_eq!(node_b.messages(None).len(), 0, "去重不得依赖 inbox 本身");
    }

    /// [v0.15.0 Medium] 去重集合必须持久化：重启后（inbox 可能已被淘汰）
    /// 新鲜度窗口内的重放不得重复入库。
    #[tokio::test]
    async fn seen_ids_persist_across_restart() {
        let dir = std::env::temp_dir().join(format!("px-mesh-{}", pexus_types::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mesh.json");
        let a = Identity::generate();
        let b = Identity::generate();
        let node_a = MeshNode::new(a, MeshConfig::default());
        let node_b = MeshNode::new_with_store(b.clone(), MeshConfig::default(), Some(path.clone()));
        let msg = node_a.compose(&node_b.npub(), "hi").unwrap();
        node_b.receive(msg.clone()).unwrap();
        node_b.inbox.write().clear(); // 模拟淘汰
        node_b.persist();
        drop(node_b);
        // 重启：store 已带 seen 集合（inbox 为空）。
        let node_b2 = MeshNode::new_with_store(b, MeshConfig::default(), Some(path.clone()));
        node_b2.receive(msg).unwrap();
        assert_eq!(node_b2.messages(None).len(), 0, "重启后去重仍须生效");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// [v0.15.0 Low] conversation.last_ts 用发送方时钟直接覆盖：偏慢的
    /// 发送方时钟令会话排序倒退，淘汰策略可能误删最新会话。
    #[tokio::test]
    async fn last_ts_never_regresses() {
        let a = Identity::generate();
        let b = Identity::generate();
        let node_a = MeshNode::new(a.clone(), MeshConfig::default());
        let node_b = MeshNode::new(b, MeshConfig::default());
        let m1 = node_a.compose(&node_b.npub(), "new").unwrap();
        node_b.receive(m1).unwrap();
        let ts1 = node_b.conversations()[0].last_ts;
        let mut m2 = node_a.compose(&node_b.npub(), "old").unwrap();
        m2.ts = ts1 - 60_000; // 偏慢 60s（新鲜度窗口内合法）
                              // ts 参与 canonical/id/签名：修改后重签。
        use sha2::Digest;
        let canonical = MeshMessage::canonical(&m2.from, &m2.to, m2.ts, &m2.body, m2.encrypted);
        m2.id = hex::encode(&sha2::Sha256::digest(canonical.as_bytes())[..16]);
        m2.sig = a.sign(canonical.as_bytes());
        node_b.receive(m2).unwrap();
        assert!(node_b.conversations()[0].last_ts >= ts1, "last_ts 不得倒退");
    }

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
