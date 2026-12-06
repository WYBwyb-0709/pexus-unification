//! 消息协议：签名、加密、去重、通道标记。
//! 正文用 AES-GCM 加密（接收方共享密钥或会话密钥），元数据最小化。

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use pexus_types::{PexusError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::identity::Identity;

/// 传输通道：P2P 直连优先，Nostr relay 备用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    P2p,
    Nostr,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::P2p => "p2p",
            Channel::Nostr => "nostr",
        }
    }
}

/// 签名消息信封。可签名、验签，正文可选加密。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeshMessage {
    /// 消息 ID = SHA256(canonical)[..16]，兼具去重键。
    pub id: String,
    /// 发送方压缩公钥 hex。
    pub from: String,
    /// 接收方压缩公钥 hex；"*" 表示广播。
    pub to: String,
    /// Unix 毫秒时间戳。
    pub ts: i64,
    /// 正文（可能是密文 base64）。
    pub body: String,
    /// 正文是否加密。
    pub encrypted: bool,
    /// 实际承载通道（签名不覆盖，仅记录；接收侧不得据此做安全决策）。
    pub channel: Channel,
    /// 发送方对 canonical 的 ECDSA 签名 hex。
    pub sig: String,
}

impl MeshMessage {
    /// 构造并签名一条消息。
    pub fn new(
        identity: &Identity,
        to: String,
        body: String,
        encrypted: bool,
        channel: Channel,
    ) -> Self {
        let ts = chrono::Utc::now().timestamp_millis();
        let from = identity.public_hex();
        let canonical = Self::canonical(&from, &to, ts, &body, encrypted);
        let id = hex::encode(&Sha256::digest(canonical.as_bytes())[..16]);
        let sig = identity.sign(canonical.as_bytes());
        Self {
            id,
            from,
            to,
            ts,
            body,
            encrypted,
            channel,
            sig,
        }
    }

    pub(crate) fn canonical(from: &str, to: &str, ts: i64, body: &str, encrypted: bool) -> String {
        format!(
            "pexus-mesh/v1|{from}|{to}|{ts}|{}|{body}",
            if encrypted { "enc" } else { "plain" }
        )
    }

    /// 验签 + 校验消息 ID 一致（防篡改）。
    pub fn verify(&self) -> Result<()> {
        let canonical = Self::canonical(&self.from, &self.to, self.ts, &self.body, self.encrypted);
        Identity::verify(&self.from, canonical.as_bytes(), &self.sig)?;
        let expected = hex::encode(&Sha256::digest(canonical.as_bytes())[..16]);
        if expected != self.id {
            return Err(PexusError::Policy("消息 ID 与内容不符".into()));
        }
        Ok(())
    }

    /// 该消息是否发给指定公钥。
    pub fn is_for(&self, public_hex: &str) -> bool {
        self.to == "*" || self.to == public_hex
    }
}

/// 从 32 字节共享密钥派生 AES 密钥（sha256 归一）。
fn aes_key(shared: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(shared);
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    key
}

/// 用双方公钥派生的对称密钥加密正文（ECDH 由上层提供 shared secret）。
pub fn encrypt_body(shared: &[u8], plaintext: &str) -> Result<String> {
    let cipher = Aes256Gcm::new_from_slice(&aes_key(shared))
        .map_err(|_| PexusError::Config("AES 密钥初始化失败".into()))?;
    let mut nonce_bytes = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext.as_bytes())
        .map_err(|_| PexusError::Policy("正文加密失败".into()))?;
    let mut packed = nonce_bytes.to_vec();
    packed.extend_from_slice(&ciphertext);
    Ok(base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        packed,
    ))
}

/// 解密正文。
pub fn decrypt_body(shared: &[u8], encoded: &str) -> Result<String> {
    let packed = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
        .map_err(|_| PexusError::Config("密文 base64 非法".into()))?;
    if packed.len() < 12 {
        return Err(PexusError::Config("密文长度不足".into()));
    }
    let cipher = Aes256Gcm::new_from_slice(&aes_key(shared))
        .map_err(|_| PexusError::Config("AES 密钥初始化失败".into()))?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&packed[..12]), &packed[12..])
        .map_err(|_| PexusError::Policy("正文解密失败（密钥不符或密文被篡改）".into()))?;
    String::from_utf8(plaintext).map_err(|_| PexusError::Config("正文非 UTF-8".into()))
}

/// 基于本地身份私钥与对方公钥做 ECDH，得到共享 secret。
pub fn shared_secret(identity: &Identity, peer_public_hex: &str) -> Result<[u8; 32]> {
    identity.ecdh_shared(peer_public_hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_sign_verify_and_tamper() {
        let a = Identity::generate();
        let b = Identity::generate();
        let msg = MeshMessage::new(&a, b.public_hex(), "hello".into(), false, Channel::P2p);
        assert!(msg.verify().is_ok());
        let mut tampered = msg.clone();
        tampered.body = "hacked".into();
        assert!(tampered.verify().is_err());
        assert!(!msg.is_for(&Identity::generate().public_hex()));
    }

    /// [v0.5.0 Medium] channel 是传输元数据，不参与签名：P2P→Nostr 降级复用同一
    /// 消息 ID 与签名。安全由签名+去重保证，接收侧不得把 channel 当作鉴权依据。
    #[test]
    fn channel_is_transport_metadata_only() {
        let a = Identity::generate();
        let b = Identity::generate();
        let msg = MeshMessage::new(&a, b.public_hex(), "hello".into(), false, Channel::P2p);
        let mut degraded = msg.clone();
        degraded.channel = Channel::Nostr;
        assert_eq!(degraded.id, msg.id, "降级通道必须复用同一 ID");
        assert!(degraded.verify().is_ok(), "channel 不参与签名，验签仍通过");
    }

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let a = Identity::generate();
        let b = Identity::generate();
        let shared_a = shared_secret(&a, &b.public_hex()).unwrap();
        let shared_b = shared_secret(&b, &a.public_hex()).unwrap();
        assert_eq!(shared_a, shared_b);
        let enc = encrypt_body(&shared_a, "你好 mesh").unwrap();
        assert_ne!(enc, "你好 mesh");
        assert_eq!(decrypt_body(&shared_b, &enc).unwrap(), "你好 mesh");
        assert!(decrypt_body(&shared_a, &enc).is_ok());
    }
}
