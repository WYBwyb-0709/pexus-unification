//! Nostr relay 备用通道：NIP-01 事件（kind 4 加密私信）+ WebSocket 发布/订阅。
//! P2P 直连失败时，消息经 relay 中转；relay 不解密正文，仅存储转发密文。
//!
//! ⚠️ 兼容性声明：本模块实现的是**私有 mesh relay 变体，不兼容标准 Nostr relay**。
//! 事件 pubkey 使用 33 字节压缩 secp256k1 公钥，签名使用 ECDSA over SHA-256；
//! 标准 NIP-01 要求 x-only（32 字节）公钥与 BIP-340 Schnorr 签名。
//! 现有 Identity 仅提供 `public_xonly_hex()`，没有 Schnorr 签名能力，
//! 而启用 secp256k1 的 schnorrsig feature 需改动依赖（本项目禁止新增依赖），
//! 因此本项不作为必修修复；本模块只能与项目自带的私有 relay 互通。

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pexus_types::{PexusError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};

use crate::identity::Identity;
use crate::message::{Channel, MeshMessage};

/// NIP-01 事件。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NostrEvent {
    pub id: String,
    pub pubkey: String,
    pub created_at: i64,
    pub kind: u32,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

impl NostrEvent {
    /// 构造并签名一个加密私信事件（kind 4）。
    /// tags[0] = ["p", 接收方压缩公钥 hex]。
    /// 注：pubkey 用 secp256k1 压缩形式（33B），签名用 ECDSA；本项目私有 relay
    /// 不要求 BIP-340 Schnorr，故为标准 Nostr 不兼容的变体（详见模块顶部说明）。
    pub fn encrypted_dm(identity: &Identity, to: &str, ciphertext: String, ts: i64) -> Self {
        let pubkey = identity.public_hex();
        let tags = vec![vec!["p".to_string(), to.to_string()]];
        // MeshMessage.ts 是毫秒；NIP-01 created_at 要求 Unix 秒。
        let created_at = ts / 1000;
        let serialized = json!([0, pubkey, created_at, 4, tags, ciphertext]);
        let canonical = serde_json::to_string(&serialized).expect("event canonical");
        let digest = Sha256::digest(canonical.as_bytes());
        let mut id_bytes = [0u8; 32];
        id_bytes.copy_from_slice(&digest);
        let id = hex::encode(id_bytes);
        let sig = identity.sign_digest(&id_bytes);
        Self {
            id,
            pubkey,
            created_at,
            kind: 4,
            tags,
            content: ciphertext,
            sig,
        }
    }

    /// NIP-01 校验：ID 重算 + Schnorr/ECDSA 签名验证。
    pub fn verify(&self) -> Result<()> {
        let serialized = json!([
            0,
            self.pubkey,
            self.created_at,
            self.kind,
            self.tags,
            self.content
        ]);
        let canonical = serde_json::to_string(&serialized).expect("event canonical");
        let digest = Sha256::digest(canonical.as_bytes());
        let mut id_bytes = [0u8; 32];
        id_bytes.copy_from_slice(&digest);
        if hex::encode(id_bytes) != self.id {
            return Err(PexusError::Policy("Nostr 事件 ID 不符".into()));
        }
        // 事件签名是对 id 32 字节摘要的 ECDSA 签名；pubkey 为压缩形式，可直接验证。
        crate::identity::Identity::verify_digest(&self.pubkey, &id_bytes, &self.sig)
    }

    /// 目标接收方公钥（x-only）。
    pub fn recipient(&self) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.first().map(|s| s == "p").unwrap_or(false))
            .and_then(|t| t.get(1))
            .map(|s| s.as_str())
    }
}

/// Nostr relay 客户端。
#[derive(Clone)]
pub struct NostrRelay {
    url: String,
}

impl NostrRelay {
    pub fn new(url: impl Into<String>) -> Self {
        Self { url: url.into() }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// 发布事件（NIP-01 ["EVENT", event]），等待 ["OK", id, true, ""]。
    pub async fn publish(&self, event: &NostrEvent) -> Result<()> {
        event.verify()?;
        let (ws, _) = tokio::time::timeout(Duration::from_secs(8), connect_async(&self.url))
            .await
            .map_err(|_| PexusError::Io("Nostr relay 连接超时".into()))?
            .map_err(|e| PexusError::Io(format!("Nostr relay 连接失败: {e}")))?;
        let (mut write, mut read) = ws.split();
        let req = json!(["EVENT", event]);
        write
            .send(WsMessage::Text(req.to_string()))
            .await
            .map_err(|e| PexusError::Io(format!("发送 EVENT 失败: {e}")))?;
        for _ in 0..8 {
            let resp = tokio::time::timeout(Duration::from_secs(6), read.next())
                .await
                .map_err(|_| PexusError::Io("等待 OK 超时".into()))?
                .ok_or_else(|| PexusError::Io("relay 提前关闭".into()))?
                .map_err(|e| PexusError::Io(format!("读响应失败: {e}")))?;
            if let WsMessage::Text(text) = resp {
                if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&text) {
                    if arr.first().and_then(|v| v.as_str()) == Some("OK")
                        && arr.get(1).and_then(|v| v.as_str()) == Some(&event.id)
                    {
                        let accepted = arr.get(2).and_then(|v| v.as_bool()).unwrap_or(false);
                        if accepted {
                            return Ok(());
                        }
                        return Err(PexusError::Policy(format!(
                            "relay 拒绝事件: {}",
                            arr.get(3).and_then(|v| v.as_str()).unwrap_or("未知原因")
                        )));
                    }
                }
            }
        }
        Err(PexusError::Io("未收到 relay OK".into()))
    }

    /// 订阅并接收发给指定公钥的事件（NIP-01 REQ），回调 handle。
    pub async fn subscribe<F>(&self, identity: Arc<Identity>, since: i64, handle: F) -> Result<()>
    where
        F: Fn(MeshMessage) + Send + Sync + 'static,
    {
        // [v0.17.0 Medium] 连接与读循环都必须有超时：relay 接受 TCP 后卡在握手、
        // 或连接静默中断但不发 FIN 时，旧实现会永久挂起 → 该 relay 通道永不重连。
        let (ws, _) = tokio::time::timeout(Duration::from_secs(8), connect_async(&self.url))
            .await
            .map_err(|_| PexusError::Io("Nostr relay 连接超时".into()))?
            .map_err(|e| PexusError::Io(format!("Nostr relay 连接失败: {e}")))?;
        let (mut write, mut read) = ws.split();
        let sub_id = "pexus-mesh";
        let req = json!([
            "REQ", sub_id,
            { "kinds": [4], "#p": [identity.public_hex()], "since": since }
        ]);
        write
            .send(WsMessage::Text(req.to_string()))
            .await
            .map_err(|e| PexusError::Io(format!("发送 REQ 失败: {e}")))?;

        let handle = Arc::new(handle);
        loop {
            // 空闲超时：超时视为半开连接，返回 Err 让外层退避重连。
            let next = tokio::time::timeout(Duration::from_secs(60), read.next()).await;
            let msg = match next {
                Err(_) => {
                    return Err(PexusError::Io(
                        "Nostr 订阅空闲超时（疑似半开连接），触发重连".into(),
                    ))
                }
                Ok(None) => break,
                Ok(Some(m)) => m,
            };
            let text = match msg {
                Ok(WsMessage::Text(t)) => t,
                Ok(WsMessage::Ping(p)) => {
                    let _ = write.send(WsMessage::Pong(p)).await;
                    continue;
                }
                Ok(_) => continue,
                Err(e) => return Err(PexusError::Io(format!("WS 读取失败: {e}"))),
            };
            let arr: Vec<Value> = match serde_json::from_str(&text) {
                Ok(a) => a,
                Err(_) => continue,
            };
            if arr.first().and_then(|v| v.as_str()) != Some("EVENT") {
                continue;
            }
            let event: NostrEvent =
                match serde_json::from_value(arr.get(2).cloned().unwrap_or_default()) {
                    Ok(e) => e,
                    Err(_) => continue,
                };
            if event.verify().is_err() || event.recipient() != Some(identity.public_hex().as_str())
            {
                continue;
            }
            // 事件正文是 MeshMessage 的 JSON 密文包装；尝试还原。
            if let Ok(msg) = serde_json::from_str::<MeshMessage>(&event.content) {
                // [v0.5.0 Medium] 不再以 msg.channel 作为接收条件：channel 是发送方
                // 声明的、不参与签名的元数据，截获者可篡改。消息确实来自 Nostr 传输
                // 已由本订阅循环保证；真实性与目标由签名 + is_for 校验，去重按 id。
                if msg.verify().is_ok() && msg.is_for(&identity.public_hex()) {
                    handle(msg);
                }
            }
        }
        Ok(())
    }
}

// verify_digest 的补充：直接对 32 字节摘要验证（Nostr event id）。
impl Identity {
    pub(crate) fn verify_digest(public_hex: &str, digest: &[u8; 32], sig_hex: &str) -> Result<()> {
        use secp256k1::{ecdsa::Signature, Message, PublicKey, Secp256k1};
        let pk_bytes =
            hex::decode(public_hex).map_err(|_| PexusError::Config("公钥 hex 非法".into()))?;
        let pk =
            PublicKey::from_slice(&pk_bytes).map_err(|_| PexusError::Config("公钥无效".into()))?;
        let sig_bytes =
            hex::decode(sig_hex).map_err(|_| PexusError::Config("签名 hex 非法".into()))?;
        if sig_bytes.len() != 64 {
            return Err(PexusError::Config("签名长度错误".into()));
        }
        let mut arr = [0u8; 64];
        arr.copy_from_slice(&sig_bytes);
        let sig =
            Signature::from_compact(&arr).map_err(|_| PexusError::Config("签名格式无效".into()))?;
        let msg = Message::from_digest(*digest);
        Secp256k1::new()
            .verify_ecdsa(&msg, &sig, &pk)
            .map_err(|_| PexusError::Policy("Nostr 事件签名验证失败".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nostr_event_sign_and_verify() {
        let a = Identity::generate();
        let b = Identity::generate();
        let event = NostrEvent::encrypted_dm(&a, &b.public_hex(), "cipher".into(), 123456);
        assert_eq!(event.kind, 4);
        assert_eq!(event.created_at, 123, "毫秒 ts 必须转换为秒");
        assert!(event.verify().is_ok());
        assert_eq!(event.recipient(), Some(b.public_hex().as_str()));
        let mut tampered = event.clone();
        tampered.content = "tampered".into();
        assert!(tampered.verify().is_err());
    }
}
