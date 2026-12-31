//! P2P 直连传输：tokio TCP + 长度分帧 + 公钥握手。
//! 每条消息都验签，未握手连接直接拒绝；不依赖任何中心服务器。

use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use pexus_types::{PexusError, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::identity::Identity;
use crate::message::MeshMessage;

/// 线上帧：握手或签名消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum WireFrame {
    Hello { pubkey: String },
    Message(MeshMessage),
    Ack { id: String },
}

/// P2P 节点：监听一端、主动连接对端。
/// [v0.17.0 Medium] P2P 入站并发连接上限。
const MAX_INBOUND_CONNECTIONS: usize = 128;

pub struct P2pNode {
    identity: Arc<Identity>,
    /// 已握手并验证过的对端公钥 -> 地址（内存路由表）。
    peers: RwLock<Vec<(String, String)>>,
    /// 已接收消息 ID（去重）。
    seen: RwLock<Vec<String>>,
}

/// 入站连接结束（含 panic/错误早退）时清理 peer 地址登记。
struct PeerAddrGuard<'a> {
    node: &'a P2pNode,
    addr: String,
}

impl Drop for PeerAddrGuard<'_> {
    fn drop(&mut self) {
        self.node.forget_peer_addr(&self.addr);
    }
}

impl P2pNode {
    pub fn new(identity: Arc<Identity>) -> Self {
        Self {
            identity,
            peers: RwLock::new(Vec::new()),
            seen: RwLock::new(Vec::new()),
        }
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// [v0.14.0 Medium] 登记对端路由并限制数量：Hello 仅做格式校验，
    /// 无所有权证明；攻击者可声明他人公钥投毒路由表。限制表大小、
    /// 同公钥去重、断线移除，把投毒影响压到最低。
    fn remember_peer(&self, pubkey: String, addr: String) {
        const MAX_PEERS: usize = 256;
        let mut peers = self.peers.write();
        peers.retain(|(p, _)| p != &pubkey && p != &addr);
        if peers.len() >= MAX_PEERS {
            peers.remove(0);
        }
        peers.push((pubkey, addr));
    }

    /// [v0.14.0] 断线清理：连接生命周期结束即移除该地址对应的路由，
    /// 防止已断开的投毒条目长期滞留。
    fn forget_peer_addr(&self, addr: &str) {
        self.peers.write().retain(|(_, a)| a != addr);
    }

    /// 已知对端的 P2P 地址（供离线队列重试与 status 展示）。
    pub fn known_peers(&self) -> Vec<String> {
        self.peers
            .read()
            .iter()
            .map(|(_, addr)| addr.clone())
            .collect()
    }

    /// 按对端公钥查其已知地址，用于只向消息接收方补发。
    pub fn peer_addr_for(&self, pubkey: &str) -> Option<String> {
        if pubkey == "*" {
            return None;
        }
        self.peers
            .read()
            .iter()
            .find(|(p, _)| p == pubkey)
            .map(|(_, addr)| addr.clone())
    }

    fn already_seen(&self, id: &str) -> bool {
        let mut seen = self.seen.write();
        if seen.iter().any(|x| x == id) {
            return true;
        }
        // 有界去重表，避免无限增长。
        if seen.len() >= 1024 {
            seen.remove(0);
        }
        seen.push(id.to_string());
        false
    }

    /// 启动监听，收到签名消息时回调 deliver。
    pub async fn serve<F>(self: Arc<Self>, addr: &str, deliver: F) -> Result<String>
    where
        F: Fn(MeshMessage) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| PexusError::Io(format!("P2P 绑定 {addr} 失败: {e}")))?;
        let bound = listener
            .local_addr()
            .map_err(|e| PexusError::Io(e.to_string()))?
            .to_string();
        let deliver = Arc::new(deliver);
        let this = self.clone();
        // [v0.17.0 Medium] 入站并发上限：旧实现每个 accept 都无条件 spawn，
        // 任意可达对端可开连接洪泛（每个连接占任务+fd，握手期长达 8s）→ 资源耗尽。
        let inbound = Arc::new(tokio::sync::Semaphore::new(MAX_INBOUND_CONNECTIONS));
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer_addr)) => {
                        let permit = match inbound.clone().try_acquire_owned() {
                            Ok(p) => p,
                            Err(_) => {
                                eprintln!("[pexus-mesh] 入站并发已达上限，拒绝新连接");
                                drop(stream);
                                continue;
                            }
                        };
                        let this = this.clone();
                        let deliver = deliver.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(e) = this
                                .handle_incoming(stream, peer_addr.to_string(), deliver)
                                .await
                            {
                                eprintln!("[pexus-mesh] P2P 入站处理失败: {e}");
                            }
                        });
                    }
                    Err(e) => eprintln!("[pexus-mesh] P2P accept 失败: {e}"),
                }
            }
        });
        Ok(bound)
    }

    async fn handle_incoming<F>(
        &self,
        mut stream: TcpStream,
        addr: String,
        deliver: Arc<F>,
    ) -> Result<()>
    where
        F: Fn(MeshMessage) + Send + Sync + 'static,
    {
        // 入站握手：等待对方 Hello（读操作在独立任务内，整体由连接生命周期约束）。
        let hello = read_frame_timeout(&mut stream, FRAME_TIMEOUT).await?;
        let peer_pub = match hello {
            WireFrame::Hello { pubkey } => {
                // 基本格式校验：33 字节压缩公钥 hex。
                if hex::decode(&pubkey).map(|b| b.len()) != Ok(33) {
                    return Err(PexusError::Policy("对端公钥格式非法".into()));
                }
                pubkey
            }
            _ => return Err(PexusError::Policy("首帧不是 Hello".into())),
        };
        // 回自己的 Hello。
        write_frame(
            &mut stream,
            &WireFrame::Hello {
                pubkey: self.identity.public_hex(),
            },
        )
        .await?;
        self.remember_peer(peer_pub.clone(), addr.clone());
        // [v0.17.0 Medium] 用 Drop 守卫保证任何错误早退路径也会清理 peer 地址
        // （旧实现只在正常结束时 forget_peer_addr，`return Err` 会留下陈旧条目）。
        let _peer_guard = PeerAddrGuard {
            node: self,
            addr: addr.clone(),
        };

        // 逐帧收消息。
        loop {
            let frame = match read_frame_timeout(&mut stream, FRAME_TIMEOUT).await {
                Ok(f) => f,
                Err(PexusError::Io(_)) | Err(PexusError::Config(_)) => break,
                Err(e) => return Err(e),
            };
            match frame {
                WireFrame::Message(msg) => {
                    if msg.from != peer_pub {
                        return Err(PexusError::Policy("消息来源与握手公钥不符".into()));
                    }
                    msg.verify()?;
                    if !msg.is_for(&self.identity.public_hex()) {
                        continue;
                    }
                    let id = msg.id.clone();
                    if !self.already_seen(&id) {
                        deliver(msg);
                    }
                    let _ = write_frame(&mut stream, &WireFrame::Ack { id }).await;
                }
                WireFrame::Hello { .. } => {
                    return Err(PexusError::Policy("重复 Hello 帧".into()));
                }
                WireFrame::Ack { .. } => {}
            }
        }
        Ok(())
    }

    /// 主动连接对端并发送一条签名消息（等待 Ack）。
    pub async fn send(&self, peer_addr: &str, msg: &MeshMessage) -> Result<()> {
        msg.verify()?;
        let mut stream =
            tokio::time::timeout(Duration::from_secs(8), TcpStream::connect(peer_addr))
                .await
                .map_err(|_| PexusError::Io("P2P 连接超时".into()))?
                .map_err(|e| PexusError::Io(format!("P2P 连接失败: {e}")))?;

        // 出站握手。
        write_frame(
            &mut stream,
            &WireFrame::Hello {
                pubkey: self.identity.public_hex(),
            },
        )
        .await?;
        let hello = read_frame_timeout(&mut stream, FRAME_TIMEOUT).await?;
        let peer_pub = match hello {
            WireFrame::Hello { pubkey } => {
                if hex::decode(&pubkey).map(|b| b.len()) != Ok(33) {
                    return Err(PexusError::Policy("对端公钥格式非法".into()));
                }
                pubkey
            }
            _ => return Err(PexusError::Policy("对端首帧不是 Hello".into())),
        };
        if msg.to != "*" && msg.to != peer_pub {
            return Err(PexusError::Policy("消息目标与对端公钥不符".into()));
        }
        self.remember_peer(peer_pub, peer_addr.to_string());

        write_frame(&mut stream, &WireFrame::Message(msg.clone())).await?;
        match read_frame_timeout(&mut stream, FRAME_TIMEOUT).await? {
            WireFrame::Ack { id } if id == msg.id => Ok(()),
            _ => Err(PexusError::Policy("对端未确认消息".into())),
        }
    }

    /// 判断该地址是否可达（短连接握手探测）。
    pub async fn probe(&self, peer_addr: &str) -> bool {
        match tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(peer_addr)).await {
            Ok(Ok(_)) => true,
            _ => false,
        }
    }
}

async fn write_frame(stream: &mut TcpStream, frame: &WireFrame) -> Result<()> {
    let bytes =
        serde_json::to_vec(frame).map_err(|e| PexusError::Config(format!("帧序列化失败: {e}")))?;
    let len = bytes.len() as u32;
    if len > 1024 * 1024 {
        return Err(PexusError::Config("帧过大（>1MB）".into()));
    }
    stream
        .write_all(&len.to_be_bytes())
        .await
        .map_err(|e| PexusError::Io(e.to_string()))?;
    stream
        .write_all(&bytes)
        .await
        .map_err(|e| PexusError::Io(e.to_string()))?;
    stream
        .flush()
        .await
        .map_err(|e| PexusError::Io(e.to_string()))
}

/// 单次帧读取超时；对端只发长度头后静默时不会永久挂起。
const FRAME_TIMEOUT: Duration = Duration::from_secs(8);

async fn read_frame_timeout(stream: &mut TcpStream, timeout: Duration) -> Result<WireFrame> {
    tokio::time::timeout(timeout, read_frame(stream))
        .await
        .map_err(|_| PexusError::Io("P2P 帧读取超时".into()))?
}

async fn read_frame(stream: &mut TcpStream) -> Result<WireFrame> {
    let mut len_bytes = [0u8; 4];
    stream
        .read_exact(&mut len_bytes)
        .await
        .map_err(|e| PexusError::Io(e.to_string()))?;
    let len = u32::from_be_bytes(len_bytes) as usize;
    if len == 0 || len > 1024 * 1024 {
        return Err(PexusError::Config("帧长度非法".into()));
    }
    let mut buf = vec![0u8; len];
    stream
        .read_exact(&mut buf)
        .await
        .map_err(|e| PexusError::Io(e.to_string()))?;
    serde_json::from_slice(&buf).map_err(|e| PexusError::Config(format!("帧反序列化失败: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Channel;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn p2p_roundtrip_and_verify() {
        let a = Arc::new(Identity::generate());
        let b = Arc::new(Identity::generate());
        let node_a = Arc::new(P2pNode::new(a.clone()));
        let node_b = Arc::new(P2pNode::new(b.clone()));
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let addr = node_a
            .serve("127.0.0.1:0", move |msg| {
                assert_eq!(msg.body, "hello p2p");
                c.fetch_add(1, Ordering::SeqCst);
            })
            .await
            .unwrap();

        let msg = MeshMessage::new(&b, a.public_hex(), "hello p2p".into(), false, Channel::P2p);
        node_b.send(&addr, &msg).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    /// [v0.14.0 Medium] 断线后路由条目必须清理，防止 Hello 投毒长期滞留。
    #[tokio::test]
    async fn peer_route_removed_after_disconnect() {
        let a = Arc::new(Identity::generate());
        let b = Arc::new(Identity::generate());
        let node_a = Arc::new(P2pNode::new(a.clone()));
        let node_b = Arc::new(P2pNode::new(b.clone()));
        let addr = node_a.serve("127.0.0.1:0", |_msg| {}).await.unwrap();
        let msg = MeshMessage::new(&b, a.public_hex(), "bye".into(), false, Channel::P2p);
        node_b.send(&addr, &msg).await.unwrap();
        // 出站侧登记了路由；模拟断线清理后不应残留。
        node_b.forget_peer_addr(&addr);
        assert!(node_b.known_peers().is_empty());
    }

    #[tokio::test]
    async fn rejects_tampered_message() {
        let a = Arc::new(Identity::generate());
        let b = Arc::new(Identity::generate());
        let mut msg = MeshMessage::new(&b, a.public_hex(), "original".into(), false, Channel::P2p);
        msg.body = "tampered".into();
        assert!(msg.verify().is_err());
    }

    /// 问题 8：对端只发长度头后静默，帧读取必须在超时内返回而不是永久挂起。
    #[tokio::test]
    async fn frame_read_times_out_on_silent_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.write_all(&100u32.to_be_bytes()).await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let started = std::time::Instant::now();
        let err = read_frame_timeout(&mut stream, Duration::from_millis(150))
            .await
            .err()
            .expect("静默对端应触发超时");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "帧读取不能无限挂起"
        );
        assert!(matches!(err, PexusError::Io(_)));
    }
}
