//! 节点身份：secp256k1 密钥对，与 Nostr 生态互通（npub/nsec bech32）。
//! 签名统一用 ECDSA over SHA-256 摘要，验证方只需公钥即可离线验签。

use pexus_types::{PexusError, Result};
use rand::rngs::OsRng;
use secp256k1::{ecdsa::Signature, Message, PublicKey, Secp256k1, SecretKey};
use sha2::{Digest, Sha256};

const HRP_NPUB: &str = "npub";
const HRP_NSEC: &str = "nsec";
const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// P2P 节点身份。私钥永不序列化进账本或日志。
#[derive(Clone)]
pub struct Identity {
    secret: SecretKey,
    public: PublicKey,
}

impl Identity {
    /// 随机生成新身份。
    pub fn generate() -> Self {
        let secp = Secp256k1::new();
        let mut rng = OsRng;
        let secret = SecretKey::new(&mut rng);
        let public = PublicKey::from_secret_key(&secp, &secret);
        Self { secret, public }
    }

    /// 从 32 字节 hex 私钥恢复（用于持久化密钥）。
    pub fn from_secret_hex(s: &str) -> Result<Self> {
        let raw = hex::decode(s.trim().trim_start_matches("0x"))
            .map_err(|e| PexusError::Config(format!("私钥 hex 非法: {e}")))?;
        if raw.len() != 32 {
            return Err(PexusError::Config("私钥必须为 32 字节".into()));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&raw);
        let secret = SecretKey::from_slice(&arr)
            .map_err(|e| PexusError::Config(format!("私钥无效: {e}")))?;
        let public = PublicKey::from_secret_key(&Secp256k1::new(), &secret);
        Ok(Self { secret, public })
    }

    /// 从 nsec（bech32）恢复。
    pub fn from_nsec(nsec: &str) -> Result<Self> {
        let (hrp, data) =
            bech32_decode(nsec).ok_or_else(|| PexusError::Config("nsec 格式非法".into()))?;
        if hrp.as_str() != HRP_NSEC {
            return Err(PexusError::Config("不是 nsec 标识".into()));
        }
        let bytes = convert_bits(&data, 5, 8, false)
            .ok_or_else(|| PexusError::Config("nsec 位转换失败".into()))?;
        Self::from_secret_hex(&hex::encode(bytes))
    }

    /// 私钥 hex（仅用于本地持久化，禁止外发）。
    pub fn secret_hex(&self) -> String {
        hex::encode(self.secret.secret_bytes())
    }

    /// 压缩公钥 hex（33 字节），Nostr 事件 pubkey 字段。
    pub fn public_hex(&self) -> String {
        hex::encode(self.public.serialize())
    }

    /// x-only 公钥 hex（32 字节），Nostr nprofile 用。
    pub fn public_xonly_hex(&self) -> String {
        hex::encode(self.public.x_only_public_key().0.serialize())
    }

    pub fn nsec(&self) -> String {
        let bytes = self.secret.secret_bytes();
        let data = convert_bits(&bytes, 8, 5, true).expect("8->5 转换");
        bech32_encode(HRP_NSEC, &data)
    }

    pub fn npub(&self) -> String {
        let bytes = self.public.serialize();
        let data = convert_bits(&bytes, 8, 5, true).expect("8->5 转换");
        bech32_encode(HRP_NPUB, &data)
    }

    /// 对任意字节签名，返回 64 字节 compact signature 的 hex。
    pub fn sign(&self, data: &[u8]) -> String {
        let digest = Sha256::digest(data);
        let msg = Message::from_digest(digest.into());
        let secp = Secp256k1::new();
        let sig: Signature = secp.sign_ecdsa(&msg, &self.secret);
        hex::encode(sig.serialize_compact())
    }

    /// 直接对 32 字节摘要签名（Nostr event id 用）。
    pub fn sign_digest(&self, digest: &[u8; 32]) -> String {
        let msg = Message::from_digest(*digest);
        let secp = Secp256k1::new();
        let sig: Signature = secp.sign_ecdsa(&msg, &self.secret);
        hex::encode(sig.serialize_compact())
    }

    /// 与对方公钥做 ECDH，返回 32 字节共享 secret（双方一致）。
    pub fn ecdh_shared(&self, peer_public_hex: &str) -> Result<[u8; 32]> {
        use secp256k1::ecdh::SharedSecret;
        let peer_bytes = hex::decode(peer_public_hex)
            .map_err(|_| PexusError::Config("对方公钥 hex 非法".into()))?;
        let peer = PublicKey::from_slice(&peer_bytes)
            .map_err(|_| PexusError::Config("对方公钥无效".into()))?;
        let shared = SharedSecret::new(&peer, &self.secret);
        let mut out = [0u8; 32];
        out.copy_from_slice(shared.as_ref());
        Ok(out)
    }

    /// 验证某公钥对数据的签名。
    pub fn verify(public_hex: &str, data: &[u8], sig_hex: &str) -> Result<()> {
        let pk_bytes =
            hex::decode(public_hex).map_err(|_| PexusError::Config("公钥 hex 非法".into()))?;
        let pk =
            PublicKey::from_slice(&pk_bytes).map_err(|_| PexusError::Config("公钥无效".into()))?;
        let sig_bytes =
            hex::decode(sig_hex).map_err(|_| PexusError::Config("签名 hex 非法".into()))?;
        if sig_bytes.len() != 64 {
            return Err(PexusError::Config("签名必须 64 字节".into()));
        }
        let mut arr = [0u8; 64];
        arr.copy_from_slice(&sig_bytes);
        let sig =
            Signature::from_compact(&arr).map_err(|_| PexusError::Config("签名格式无效".into()))?;
        let digest = Sha256::digest(data);
        let msg = Message::from_digest(digest.into());
        Secp256k1::new()
            .verify_ecdsa(&msg, &sig, &pk)
            .map_err(|_| PexusError::Policy("签名验证失败".into()))
    }
}

/// 从 npub/nsec/hex 公钥解出 33 字节压缩公钥。
pub fn resolve_public_key(value: &str) -> Result<String> {
    let v = value.trim();
    if v.starts_with("npub1") {
        let (hrp, data) =
            bech32_decode(v).ok_or_else(|| PexusError::Config("npub 格式非法".into()))?;
        if hrp.as_str() != HRP_NPUB {
            return Err(PexusError::Config("不是 npub 标识".into()));
        }
        let bytes = convert_bits(&data, 5, 8, false)
            .ok_or_else(|| PexusError::Config("npub 位转换失败".into()))?;
        if bytes.len() != 33 {
            return Err(PexusError::Config("npub 解码长度错误".into()));
        }
        Ok(hex::encode(bytes))
    } else {
        let bytes = hex::decode(v.trim_start_matches("0x"))
            .map_err(|_| PexusError::Config("目标必须是 npub 或 33 字节 hex 公钥".into()))?;
        if bytes.len() != 33 {
            return Err(PexusError::Config("公钥必须 33 字节".into()));
        }
        Ok(hex::encode(bytes))
    }
}

fn polymod(values: &[u8]) -> u32 {
    let mut chk = 1u32;
    for &v in values {
        let top = chk >> 25;
        chk = (chk & 0x1ffffff) << 5 ^ v as u32;
        for (i, gen) in [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3]
            .iter()
            .enumerate()
        {
            if (top >> i) & 1 == 1 {
                chk ^= gen;
            }
        }
    }
    chk
}

fn hrp_expand(hrp: &str) -> Vec<u8> {
    let mut out: Vec<u8> = hrp.bytes().map(|b| b >> 5).collect();
    out.push(0);
    out.extend(hrp.bytes().map(|b| b & 31));
    out
}

fn bech32_encode(hrp: &str, data: &[u8]) -> String {
    let mut values: Vec<u8> = hrp_expand(hrp);
    values.extend_from_slice(data);
    values.extend_from_slice(&[0; 6]);
    let pm = polymod(&values) ^ 1;
    let checksum: Vec<u8> = (0..6).map(|i| ((pm >> (5 * (5 - i))) & 31) as u8).collect();
    let mut out = String::with_capacity(hrp.len() + 1 + data.len() + 6);
    out.push_str(hrp);
    out.push('1');
    for &v in data.iter().chain(checksum.iter()) {
        out.push(CHARSET[v as usize] as char);
    }
    out
}

fn bech32_decode(s: &str) -> Option<(String, Vec<u8>)> {
    if s.len() > 90 {
        return None;
    }
    if s.to_ascii_lowercase() != s && s.to_ascii_uppercase() != s {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let pos = lower.rfind('1')?;
    if pos < 1 || pos + 7 > lower.len() {
        return None;
    }
    let hrp = &lower[..pos];
    let mut data = Vec::new();
    for c in lower[pos + 1..].bytes() {
        let idx = CHARSET.iter().position(|&x| x == c)? as u8;
        data.push(idx);
    }
    let mut values = hrp_expand(hrp);
    values.extend_from_slice(&data);
    if polymod(&values) != 1 {
        return None;
    }
    data.truncate(data.len() - 6);
    Some((hrp.to_string(), data))
}

fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Option<Vec<u8>> {
    let mut acc = 0u32;
    let mut bits = 0u32;
    let maxv = (1 << to) - 1;
    let mut out = Vec::new();
    for &value in data {
        if (value as u32) >> from != 0 {
            return None;
        }
        acc = (acc << from) | value as u32;
        bits += from;
        while bits >= to {
            bits -= to;
            out.push(((acc >> bits) & maxv) as u8);
        }
    }
    if pad {
        if bits > 0 {
            out.push(((acc << (to - bits)) & maxv) as u8);
        }
    } else if bits >= from || ((acc << (to - bits)) & maxv) != 0 {
        return None;
    }
    Some(out)
}

// 返回借用自输入的 hrp 需要生命周期标注；上面的签名依赖省略，以静态 hrp 常量比较规避。
// 实际上 bech32_decode 返回 &str 借用参数，Rust 会自动推断生命周期。

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_roundtrip_and_signing() {
        let a = Identity::generate();
        let b = Identity::from_secret_hex(&a.secret_hex()).unwrap();
        assert_eq!(a.public_hex(), b.public_hex());
        assert_eq!(a.npub(), b.npub());
        let sig = a.sign(b"hello mesh");
        assert!(Identity::verify(&a.public_hex(), b"hello mesh", &sig).is_ok());
        assert!(Identity::verify(&a.public_hex(), b"tampered", &sig).is_err());
    }

    #[test]
    fn nsec_recovery() {
        let a = Identity::generate();
        let nsec = a.nsec();
        assert!(nsec.starts_with("nsec1"));
        let b = Identity::from_nsec(&nsec).unwrap();
        assert_eq!(a.public_hex(), b.public_hex());
    }

    #[test]
    fn npub_resolution() {
        let a = Identity::generate();
        assert_eq!(resolve_public_key(&a.npub()).unwrap(), a.public_hex());
        assert_eq!(resolve_public_key(&a.public_hex()).unwrap(), a.public_hex());
    }
}
