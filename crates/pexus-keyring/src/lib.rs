//! OS keyring 凭证注入（§9.7 / §13.1 / §16.2）。
//!
//! 配置层只保存 `keyring://service/user` 引用，不保存明文。
//! `OsKeyProvider` 对接操作系统凭据存储；`MemoryKeyProvider` 用于测试与隔离环境。

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;
use pexus_types::{PexusError, Result};

/// 凭证提供者。
pub trait KeyProvider: Send + Sync {
    fn get(&self, reference: &str) -> Result<String>;
    fn set(&self, reference: &str, secret: &str) -> Result<()>;
    fn delete(&self, reference: &str) -> Result<()>;

    /// 精确来源判定（用于状态展示）。默认实现：能 get 到即视为 keyring。
    /// 分层提供者会覆写为区分 keyring / environment / missing。
    fn credential_source(&self, reference: &str) -> CredentialSource {
        if self.get(reference).is_ok() {
            CredentialSource::Keyring
        } else {
            CredentialSource::Missing
        }
    }
}

/// 由凭证引用推导约定的环境变量名：`keyring://pexus/agnes` → `AGNES_API_KEY`。
///
/// 这让「环境变量临时注入」与「keyring 持久保存」走同一套引用，用户无需记两套命名。
/// user 段中的非字母数字字符转为下划线，如 `ssh/dev-box` → `SSH_DEV_BOX_API_KEY`。
pub fn env_var_for_reference(reference: &str) -> Option<String> {
    let (_, user) = parse_reference(reference).ok()?;
    let mut normalized = String::new();
    for c in user.chars() {
        if c.is_ascii_alphanumeric() {
            normalized.push(c.to_ascii_uppercase());
        } else {
            normalized.push('_');
        }
    }
    if normalized.is_empty() {
        return None;
    }
    Some(format!("{normalized}_API_KEY"))
}

/// 凭证脱敏指纹，仅用于状态展示；绝不可用于认证。
///
/// 只保留前 3 位与后 4 位（业界惯例的末四位识别），长度不足 8 时全打码。
pub fn credential_fingerprint(secret: &str) -> String {
    let s = secret.trim();
    let len = s.chars().count();
    if len == 0 {
        return "<empty>".into();
    }
    if len <= 8 {
        return format!("****(len={len})");
    }
    let head: String = s.chars().take(3).collect();
    let tail: String = s.chars().skip(len - 4).collect();
    format!("{head}…{tail}(len={len})")
}

/// 解析 `keyring://service/user` 引用。
pub fn parse_reference(reference: &str) -> Result<(String, String)> {
    let rest = reference
        .strip_prefix("keyring://")
        .ok_or_else(|| PexusError::Config(format!("非 keyring 引用: {reference}")))?;
    let mut parts = rest.splitn(2, '/');
    let service = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PexusError::Config("keyring 引用缺少 service".into()))?;
    let user = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PexusError::Config("keyring 引用缺少 user".into()))?;
    Ok((service.to_string(), user.to_string()))
}

/// 操作系统凭据存储提供者。
pub struct OsKeyProvider;

impl KeyProvider for OsKeyProvider {
    fn get(&self, reference: &str) -> Result<String> {
        let (service, user) = parse_reference(reference)?;
        let entry = keyring::Entry::new(&service, &user)
            .map_err(|e| PexusError::External(format!("打开 keyring 失败: {e}")))?;
        entry
            .get_password()
            .map_err(|e| PexusError::NotFound(format!("keyring 凭证不存在: {e}")))
    }

    fn set(&self, reference: &str, secret: &str) -> Result<()> {
        let (service, user) = parse_reference(reference)?;
        let entry = keyring::Entry::new(&service, &user)
            .map_err(|e| PexusError::External(format!("打开 keyring 失败: {e}")))?;
        entry
            .set_password(secret)
            .map_err(|e| PexusError::External(format!("写入 keyring 失败: {e}")))
    }

    fn delete(&self, reference: &str) -> Result<()> {
        let (service, user) = parse_reference(reference)?;
        let entry = keyring::Entry::new(&service, &user)
            .map_err(|e| PexusError::External(format!("打开 keyring 失败: {e}")))?;
        entry
            .delete_credential()
            .map_err(|e| PexusError::External(format!("删除 keyring 凭证失败: {e}")))
    }
}

/// 内存凭证提供者：测试、CI 与隔离部署使用。
#[derive(Default)]
pub struct MemoryKeyProvider {
    secrets: RwLock<BTreeMap<String, String>>,
}

impl MemoryKeyProvider {
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeyProvider for MemoryKeyProvider {
    fn get(&self, reference: &str) -> Result<String> {
        parse_reference(reference)?;
        self.secrets
            .read()
            .get(reference)
            .cloned()
            .ok_or_else(|| PexusError::NotFound(format!("凭证不存在: {reference}")))
    }

    fn set(&self, reference: &str, secret: &str) -> Result<()> {
        parse_reference(reference)?;
        self.secrets
            .write()
            .insert(reference.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, reference: &str) -> Result<()> {
        parse_reference(reference)?;
        self.secrets.write().remove(reference);
        Ok(())
    }
}

/// 凭证来源（用于状态展示，便于用户理解「以为在用哪个 / 实际在用哪个」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    /// 操作系统钥匙串
    Keyring,
    /// 约定环境变量
    Environment,
    /// 未配置
    Missing,
}

impl CredentialSource {
    pub fn as_str(self) -> &'static str {
        match self {
            CredentialSource::Keyring => "keyring",
            CredentialSource::Environment => "environment",
            CredentialSource::Missing => "missing",
        }
    }
}

/// 分层凭证提供者：优先读系统钥匙串，未命中回退约定环境变量。
///
/// 这是「密钥管理器持久化 + 环境变量临时注入」组合的落地：
/// - `auth setup` 把 key 写入 keyring（持久、不落明文文件）；
/// - CI / 临时会话直接设 `<PROVIDER>_API_KEY`（如 `AGNES_API_KEY`）即可覆盖；
/// - `source()` / `fingerprint()` 只暴露来源与脱敏指纹，不泄露明文。
pub struct LayeredKeyProvider {
    primary: SharedKeyProvider,
    /// 本进程内已写入的凭证缓存：保证「setup 写入后立即探测可用」，
    /// 也覆盖 OS keyring 无后台服务（如无头容器）时 set 成功但 get 读不回的情况。
    session_cache: RwLock<BTreeMap<String, String>>,
}

impl LayeredKeyProvider {
    /// 生产构造：主存储为 OS keyring。
    pub fn new() -> Self {
        Self {
            primary: Arc::new(OsKeyProvider),
            session_cache: RwLock::new(BTreeMap::new()),
        }
    }

    /// 自定义主存储（测试 / 隔离部署用）。
    pub fn with_primary(primary: SharedKeyProvider) -> Self {
        Self {
            primary,
            session_cache: RwLock::new(BTreeMap::new()),
        }
    }

    /// 查询某个引用实际命中的来源（会话缓存 > keyring > 环境变量），不返回值。
    pub fn source(&self, reference: &str) -> CredentialSource {
        if self.session_cache.read().contains_key(reference) {
            CredentialSource::Keyring
        } else if self.primary.get(reference).is_ok() {
            CredentialSource::Keyring
        } else if env_var_for_reference(reference)
            .and_then(|v| std::env::var(v).ok())
            .is_some()
        {
            CredentialSource::Environment
        } else {
            CredentialSource::Missing
        }
    }

    /// 脱敏指纹：仅展示，绝不返回完整凭证。
    pub fn fingerprint(&self, reference: &str) -> Option<String> {
        if let Some(secret) = self.session_cache.read().get(reference) {
            return Some(credential_fingerprint(secret));
        }
        if let Ok(secret) = self.primary.get(reference) {
            return Some(credential_fingerprint(&secret));
        }
        env_var_for_reference(reference)
            .and_then(|v| std::env::var(v).ok())
            .map(|s| credential_fingerprint(&s))
    }
}

impl Default for LayeredKeyProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyProvider for LayeredKeyProvider {
    fn get(&self, reference: &str) -> Result<String> {
        // 0) 本进程内刚写入的凭证（setup → probe 一致性）；
        // 1) 系统钥匙串；2) 约定环境变量兜底。
        if let Some(secret) = self.session_cache.read().get(reference) {
            if !secret.is_empty() {
                return Ok(secret.clone());
            }
        }
        if let Ok(secret) = self.primary.get(reference) {
            if !secret.trim().is_empty() {
                return Ok(secret);
            }
        }
        let var = env_var_for_reference(reference).ok_or_else(|| {
            PexusError::NotFound(format!("凭证不存在且无法推导环境变量: {reference}"))
        })?;
        std::env::var(&var)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                PexusError::NotFound(format!(
                    "凭证不存在: {reference}（已查 keyring 与环境变量 {var}）"
                ))
            })
    }

    /// 写入落到主存储（keyring）并缓存到本进程，保证写入后立即可读。
    fn set(&self, reference: &str, secret: &str) -> Result<()> {
        let result = self.primary.set(reference, secret);
        // 无论 keyring 是否可用，都缓存到本进程会话，确保当前流程可用。
        self.session_cache
            .write()
            .insert(reference.to_string(), secret.to_string());
        result
    }

    fn delete(&self, reference: &str) -> Result<()> {
        self.session_cache.write().remove(reference);
        self.primary.delete(reference)
    }

    fn credential_source(&self, reference: &str) -> CredentialSource {
        self.source(reference)
    }
}

/// 运行时注入用类型别名。
pub type SharedKeyProvider = Arc<dyn KeyProvider>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reference() {
        assert_eq!(
            parse_reference("keyring://pexus/deepseek").unwrap(),
            ("pexus".into(), "deepseek".into())
        );
        assert!(parse_reference("plaintext").is_err());
        assert!(parse_reference("keyring://pexus").is_err());
    }

    #[test]
    fn memory_provider_roundtrip() {
        let p = MemoryKeyProvider::new();
        let r = "keyring://pexus/ssh/dev-box";
        assert!(p.get(r).is_err());
        p.set(r, "secret").unwrap();
        assert_eq!(p.get(r).unwrap(), "secret");
        p.delete(r).unwrap();
        assert!(p.get(r).is_err());
    }

    #[test]
    fn shared_provider_is_object_safe() {
        let p: SharedKeyProvider = Arc::new(MemoryKeyProvider::new());
        p.set("keyring://pexus/model", "k").unwrap();
        assert_eq!(p.get("keyring://pexus/model").unwrap(), "k");
    }

    #[test]
    fn derives_env_var_name() {
        assert_eq!(
            env_var_for_reference("keyring://pexus/agnes").as_deref(),
            Some("AGNES_API_KEY")
        );
        assert_eq!(
            env_var_for_reference("keyring://pexus/ssh/dev-box").as_deref(),
            Some("SSH_DEV_BOX_API_KEY")
        );
        assert!(env_var_for_reference("plaintext").is_none());
    }

    #[test]
    fn fingerprint_never_leaks_full_secret() {
        // 假 key：仅用于验证脱敏逻辑，绝不放真实凭证。
        let secret = "sk-TESTONLY0000000000000000000000000000ABCD";
        let fp = credential_fingerprint(secret);
        let tail: String = secret.chars().skip(secret.chars().count() - 4).collect();
        assert!(!fp.contains(secret));
        assert!(fp.starts_with("sk-"));
        assert!(fp.contains(&tail), "指纹应含末四位用于识别: {fp}");
        assert!(fp.contains(&format!("(len={})", secret.chars().count())));
        assert!(credential_fingerprint("short").contains("****"));
    }

    #[test]
    fn layered_prefers_keyring_then_env() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let var = format!("PX_TEST_KEY_{n}");
        let reference = format!("keyring://px-test-{n}/provider");

        let primary = Arc::new(MemoryKeyProvider::new());
        let layered = LayeredKeyProvider::with_primary(primary.clone());
        // 无任何来源
        assert_eq!(layered.source(&reference), CredentialSource::Missing);
        assert!(layered.get(&reference).is_err());

        // 仅环境变量：source 识别为 Environment，get 回退成功
        let derived = env_var_for_reference(&reference).unwrap();
        std::env::set_var(&derived, "env-secret-value");
        assert_eq!(layered.source(&reference), CredentialSource::Environment);
        assert_eq!(layered.get(&reference).unwrap(), "env-secret-value");
        assert!(layered.fingerprint(&reference).unwrap().starts_with("env"));

        // keyring 命中后优先于环境变量
        primary.set(&reference, "keyring-secret-value").unwrap();
        assert_eq!(layered.source(&reference), CredentialSource::Keyring);
        assert_eq!(layered.get(&reference).unwrap(), "keyring-secret-value");

        std::env::remove_var(&var);
        std::env::remove_var(&derived);
    }

    #[test]
    fn session_cache_makes_set_immediately_readable() {
        // 模拟一个「写入成功但读不回」的坏 keyring（无头容器常见）。
        struct WriteOnlyProvider(MemoryKeyProvider);
        impl KeyProvider for WriteOnlyProvider {
            fn get(&self, _: &str) -> Result<String> {
                Err(PexusError::NotFound("读不到".into()))
            }
            fn set(&self, r: &str, s: &str) -> Result<()> {
                self.0.set(r, s)
            }
            fn delete(&self, r: &str) -> Result<()> {
                self.0.delete(r)
            }
        }
        let reference = "keyring://pexus/session-test";
        let layered =
            LayeredKeyProvider::with_primary(Arc::new(WriteOnlyProvider(MemoryKeyProvider::new())));
        assert_eq!(layered.source(reference), CredentialSource::Missing);
        assert!(layered.set(reference, "just-written").is_ok());
        // 尽管底层读不回，会话缓存让写入后立即生效。
        assert_eq!(layered.get(reference).unwrap(), "just-written");
        assert_eq!(layered.source(reference), CredentialSource::Keyring);
        let fp = layered.fingerprint(reference).unwrap();
        assert!(!fp.contains("just-written"), "指纹不应泄露完整值");
        assert!(fp.starts_with("jus"));
        layered.delete(reference).unwrap();
        assert_eq!(layered.source(reference), CredentialSource::Missing);
    }
}
