//! # pexus-mirror
//!
//! 多源语义镜像（§2.3 / §6）。不映射 API，映射语义空间。
//! R1 支持 cordis(DSH) 与 opencode；未镜像调用降级为 OpaqueCall。

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::{new_id, PexusError, Result};

/// 镜像源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MirrorSource {
    Cordis,
    Opencode,
}

impl MirrorSource {
    pub fn as_str(self) -> &'static str {
        match self {
            MirrorSource::Cordis => "cordis",
            MirrorSource::Opencode => "opencode",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cordis" | "dsh" => Some(MirrorSource::Cordis),
            "opencode" => Some(MirrorSource::Opencode),
            _ => None,
        }
    }
}

/// 可逆性。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reversibility {
    None,
    Full,
    Partial,
}

/// 语义维度。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dimension {
    /// 对应的 PEXUS 语义。
    pub pexus: String,
    pub semantics: String,
    pub reversibility: Reversibility,
    /// 外部 API 匹配模式（glob）。
    #[serde(default)]
    pub matches: Vec<String>,
}

/// 镜像定义（安全敏感配置：必须签名、版本锁定、可回滚）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorDefinition {
    pub mirror: u32,
    pub source: MirrorSource,
    pub security_sensitive: bool,
    pub version_lock: String,
    #[serde(default)]
    pub dimensions: BTreeMap<String, Dimension>,
    /// 内容签名（sha256 hex）。
    pub signature: Option<String>,
}

impl MirrorDefinition {
    /// 计算内容哈希（不含签名字段）。
    pub fn content_hash(&self) -> String {
        let mut clone = self.clone();
        clone.signature = None;
        let body = serde_yaml::to_string(&clone).unwrap_or_default();
        hex::encode(Sha256::digest(body.as_bytes()))
    }

    pub fn verify_signature(&self) -> Result<()> {
        let expected = self
            .signature
            .clone()
            .ok_or_else(|| PexusError::Contract("镜像定义未签名，拒绝加载".into()))?;
        if expected != self.content_hash() {
            return Err(PexusError::Contract("镜像定义签名不匹配".into()));
        }
        Ok(())
    }

    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let def: Self =
            serde_yaml::from_str(yaml).map_err(|e| PexusError::Serialization(e.to_string()))?;
        if def.mirror != 1 {
            return Err(PexusError::Config("不支持的 mirror 版本".into()));
        }
        Ok(def)
    }

    pub fn sign(&mut self) {
        self.signature = Some(self.content_hash());
    }
}

/// 翻译结果。
#[derive(Debug, Clone)]
pub enum Translation {
    /// 已映射为 PEXUS 语义。
    Mapped {
        dimension: String,
        pexus_semantic: String,
        reversibility: Reversibility,
    },
    /// 降级为 OpaqueCall：整体审批、原始记录、归因止于调用边界。
    Opaque { reason: String, api: String },
}

/// 全局 OpaqueCall 开关。
pub struct OpaquePolicy {
    enabled: RwLock<bool>,
}

/// [v0.17.0 Low] `derive(Default)` 会让 enabled=false（与 `new()` 相反）：
/// 任何 `Default::default()` 构造的组合根都会把未镜像调用硬拒绝，
/// 而不是按设计降级为 OpaqueCall 记录。
impl Default for OpaquePolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl OpaquePolicy {
    pub fn new() -> Self {
        Self {
            enabled: RwLock::new(true),
        }
    }
    pub fn set_enabled(&self, enabled: bool) {
        *self.enabled.write() = enabled;
    }
    pub fn is_enabled(&self) -> bool {
        *self.enabled.read()
    }
}

/// Mirror：加载镜像定义并翻译外部调用。
pub struct Mirror {
    definitions: RwLock<BTreeMap<String, MirrorDefinition>>,
    opaque: Arc<OpaquePolicy>,
    /// 版本漂移时记录警告。
    warnings: RwLock<Vec<String>>,
}

impl Mirror {
    pub fn new() -> Self {
        Self {
            definitions: RwLock::new(BTreeMap::new()),
            opaque: Arc::new(OpaquePolicy::new()),
            warnings: RwLock::new(Vec::new()),
        }
    }

    pub fn opaque_policy(&self) -> Arc<OpaquePolicy> {
        self.opaque.clone()
    }

    /// 加载定义（默认校验签名；测试可跳过）。
    pub fn load(&self, def: MirrorDefinition, verify: bool) -> Result<()> {
        if verify {
            def.verify_signature()?;
        }
        let key = format!("{}@{}", def.source.as_str(), def.version_lock);
        self.definitions.write().insert(key, def);
        Ok(())
    }

    /// 探测到版本漂移：加载对应镜像定义；缺失则标记降级。
    pub fn load_detected(
        &self,
        source: MirrorSource,
        detected: &str,
        defs: &[MirrorDefinition],
    ) -> Result<()> {
        let key = format!("{}@{}", source.as_str(), detected);
        if self.definitions.read().contains_key(&key) {
            return Ok(());
        }
        if let Some(def) = defs
            .iter()
            .find(|d| d.source == source && d.version_lock == detected)
        {
            self.load(def.clone(), true)?;
        } else {
            self.warnings.write().push(format!(
                "source={} version={} 无镜像定义，调用降级为 OpaqueCall",
                source.as_str(),
                detected
            ));
        }
        Ok(())
    }

    pub fn warnings(&self) -> Vec<String> {
        self.warnings.read().clone()
    }

    pub fn definitions(&self) -> Vec<MirrorDefinition> {
        self.definitions.read().values().cloned().collect()
    }

    /// 翻译外部 API 调用为 PEXUS 语义。
    pub fn translate(&self, source: MirrorSource, version: &str, api: &str) -> Translation {
        let key = format!("{}@{}", source.as_str(), version);
        let defs = self.definitions.read();
        let def = match defs.get(&key) {
            Some(d) => d,
            None => {
                return Translation::Opaque {
                    reason: "未加载对应版本的镜像定义".into(),
                    api: api.into(),
                }
            }
        };
        for (name, dim) in &def.dimensions {
            for pattern in &dim.matches {
                if glob_match(pattern, api) {
                    return Translation::Mapped {
                        dimension: name.clone(),
                        pexus_semantic: dim.pexus.clone(),
                        reversibility: dim.reversibility,
                    };
                }
            }
        }
        Translation::Opaque {
            reason: "API 未匹配任何语义维度".into(),
            api: api.into(),
        }
    }

    /// 构造 OpaqueCall 事件（整体审批、opaque_causation）。
    pub fn opaque_event(
        &self,
        ctx: &CausationContext,
        api: &str,
        payload: serde_json::Value,
    ) -> Result<RawEvent> {
        if !self.opaque.is_enabled() {
            return Err(PexusError::Policy("OpaqueCall 已被全局禁用".into()));
        }
        let event = RawEvent::new(
            EventType::OpaqueCall,
            &ctx.session,
            &ctx.correlation_id,
            serde_json::json!({"api": api, "payload": payload, "approval": "required"}),
        )
        .inherit(ctx)
        .opaque();
        Ok(event)
    }
}

/// [v0.11.0 High] 迭代glob匹配，O(pattern × text)时间、O(text)空间，无递归栈风险。
/// 输入设硬上限，防止超长 pattern/text 造成内存与回溯放大（原递归实现
/// `pattern="*"` + 20万字符即栈溢出，`*a*a*a...` 还有多项式回溯）。
fn glob_match(pattern: &str, text: &str) -> bool {
    const MAX_LEN: usize = 4096;
    if pattern.len() > MAX_LEN || text.len() > MAX_LEN {
        return false;
    }
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    // dp[j] = 前 i 个 pattern 字符能否匹配前 j 个 text 字符；逐行滚动。
    let mut prev = vec![false; t.len() + 1];
    prev[0] = true;
    for &pc in p {
        let mut cur = vec![false; t.len() + 1];
        match pc {
            b'*' => {
                cur[0] = prev[0];
                for j in 1..=t.len() {
                    cur[j] = prev[j] || cur[j - 1];
                }
            }
            b'?' => {
                for j in 1..=t.len() {
                    cur[j] = prev[j - 1];
                }
            }
            c => {
                for j in 1..=t.len() {
                    cur[j] = prev[j - 1] && c == t[j - 1];
                }
            }
        }
        prev = cur;
    }
    prev[t.len()]
}

/// 默认镜像定义（cordis 与 opencode）。R1 内置，签名在安装时计算。
pub fn builtin_definitions() -> Vec<MirrorDefinition> {
    let mut cordis = MirrorDefinition {
        mirror: 1,
        source: MirrorSource::Cordis,
        security_sensitive: true,
        version_lock: "cordis@r1".into(),
        dimensions: BTreeMap::new(),
        signature: None,
    };
    cordis.dimensions.insert(
        "inject".into(),
        Dimension {
            pexus: "CapabilityRequest".into(),
            semantics: "request-response".into(),
            reversibility: Reversibility::None,
            matches: vec!["ctx.inject".into(), "ctx.using".into(), "ctx.get".into()],
        },
    );
    cordis.dimensions.insert(
        "effect".into(),
        Dimension {
            pexus: "ReversibleEffect".into(),
            semantics: "register-dispose".into(),
            reversibility: Reversibility::Full,
            matches: vec!["ctx.effect".into(), "ctx.onCleanup".into()],
        },
    );
    cordis.dimensions.insert(
        "event".into(),
        Dimension {
            pexus: "LifecycleSignal".into(),
            semantics: "pub-sub".into(),
            reversibility: Reversibility::Full,
            matches: vec!["ctx.on".into(), "ctx.emit".into()],
        },
    );
    cordis.dimensions.insert(
        "registry".into(),
        Dimension {
            pexus: "RegistryCommit".into(),
            semantics: "commit-rollback".into(),
            reversibility: Reversibility::Full,
            matches: vec!["ctx.tools.register".into(), "ctx.commands.register".into()],
        },
    );

    let mut opencode = MirrorDefinition {
        mirror: 1,
        source: MirrorSource::Opencode,
        security_sensitive: true,
        version_lock: "opencode@r1".into(),
        dimensions: BTreeMap::new(),
        signature: None,
    };
    opencode.dimensions.insert(
        "registry".into(),
        Dimension {
            pexus: "RegistryCommit".into(),
            semantics: "tool-register".into(),
            reversibility: Reversibility::Full,
            matches: vec!["plugin.tool.register".into(), "tool.define".into()],
        },
    );
    opencode.dimensions.insert(
        "event".into(),
        Dimension {
            pexus: "LifecycleSignal".into(),
            semantics: "hook".into(),
            reversibility: Reversibility::Full,
            matches: vec!["plugin.on".into(), "hook.register".into()],
        },
    );
    opencode.dimensions.insert(
        "inject".into(),
        Dimension {
            pexus: "CapabilityRequest".into(),
            semantics: "config-read".into(),
            reversibility: Reversibility::None,
            matches: vec![
                "config.get".into(),
                "provider.call".into(),
                "session.read".into(),
            ],
        },
    );

    let mut out = vec![cordis, opencode];
    for d in &mut out {
        d.sign();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_and_unknown() {
        let m = Mirror::new();
        for mut d in builtin_definitions() {
            // 内置定义已签名，重新签以保证与内容一致
            d.sign();
            m.load(d, true).unwrap();
        }
        match m.translate(MirrorSource::Cordis, "cordis@r1", "ctx.effect") {
            Translation::Mapped { pexus_semantic, .. } => {
                assert_eq!(pexus_semantic, "ReversibleEffect")
            }
            _ => panic!("should map"),
        }
        match m.translate(MirrorSource::Opencode, "opencode@r1", "mystery.api") {
            Translation::Opaque { .. } => {}
            _ => panic!("should be opaque"),
        }
    }

    #[test]
    fn signature_required() {
        let m = Mirror::new();
        let mut d = builtin_definitions()[0].clone();
        d.signature = None;
        assert!(m.load(d, true).is_err());
        let mut d2 = builtin_definitions()[0].clone();
        d2.version_lock = "cordis@bad".into();
        assert!(m.load(d2, true).is_err()); // 签名不再匹配
    }

    #[test]
    fn opaque_event_flags_causation() {
        let m = Mirror::new();
        let ctx = CausationContext::root("s", pexus_types::Mode::Standard);
        let e = m
            .opaque_event(&ctx, "mystery.api", serde_json::json!({}))
            .unwrap();
        assert!(e.opaque_causation);
        assert_eq!(e.event_type, EventType::OpaqueCall);
        m.opaque_policy().set_enabled(false);
        assert!(m.opaque_event(&ctx, "x", serde_json::json!({})).is_err());
    }

    /// [v0.11.0 High 回归] glob 匹配：语义正确 + 超长输入安全返回（不栈溢出/不卡死）。
    #[test]
    fn glob_match_is_bounded_and_correct() {
        assert!(glob_match("tools.*", "tools.git"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "ac"));
        assert!(glob_match("*a*a*a", "baaa"));
        assert!(!glob_match("*a*a*a", "baaac")); // 必须以 a 结尾
                                                 // 超长 pattern/text 直接拒绝，避免旧递归实现的栈溢出与多项式回溯。
        let huge = "x".repeat(200_000);
        assert!(!glob_match("*", &huge));
        assert!(!glob_match(&huge, "x"));
    }
}
