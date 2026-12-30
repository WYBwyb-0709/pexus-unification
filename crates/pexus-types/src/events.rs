//! 因果账本数据模型（§2.5 / §8）。
//!
//! 三层：原始事件层（append-only）→ 因果图索引层（可重建）→ 视图层（脱敏/保留/分叉/导出）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{new_id, Mode, PexusError, Result};

/// 事件类型全集。新增事件只能追加，不得重命名或删除（账本格式永续）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    ToolCall,
    PluginMount,
    SkillInvoke,
    ForgeDraft,
    Approval,
    ModeSwitch,
    OpaqueCall,
    Redaction,
    Tombstone,
    Merge,
    GuideLoad,
    ToolCatalogSearch,
    ToolEnable,
    SubagentSpawn,
    SubagentResult,
    SubagentCancel,
    AskRequest,
    AskResponse,
    ModelProbe,
    ModelChat,
    BenchmarkRun,
    BenchmarkResult,
    UnifychatImport,
    UnifychatSync,
    RemoteConnect,
    RemoteExec,
    RemoteDisconnect,
    RemoteSync,
    ConfigChange,
    PluginCrash,
    Halt,
    GuideRefresh,
    PluginUnmount,
    /// [v0.6.0] 策略/审批/急停拒绝事件（审计必需：拒绝也要留痕）。
    PolicyDenied,
}

impl EventType {
    /// 是否为高风险事件（Ledger 缺失时默认拒绝这些事件对应的操作）。
    pub fn is_high_risk(&self) -> bool {
        matches!(
            self,
            EventType::OpaqueCall
                | EventType::ForgeDraft
                | EventType::SubagentSpawn
                | EventType::RemoteExec
                | EventType::RemoteSync
                | EventType::UnifychatImport
                | EventType::Merge
        )
    }

    /// 事件是否为因果图的结构性边（而非普通动作）。
    pub fn is_structural(&self) -> bool {
        matches!(
            self,
            EventType::Merge | EventType::Redaction | EventType::Tombstone | EventType::ModeSwitch
        )
    }
}

/// 原始事件：append-only、本地加密（加密由 Ledger 实现负责）、不可静默篡改。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawEvent {
    /// 事件唯一 ID（ULID/UUID）。
    pub event_id: String,
    /// 事件类型。
    pub event_type: EventType,
    /// Unix 毫秒时间戳。
    pub ts_ms: i64,
    /// 会话 ID。
    pub session: String,
    /// 关联 ID：一次用户请求/一条因果链的入口标识。
    pub correlation_id: String,
    /// 因果 ID：本操作的唯一标识。
    pub causation_id: String,
    /// 父 span： causal graph 中的父节点 causation_id。
    pub parent_span: Option<String>,
    /// 模式快照。
    pub mode: Mode,
    /// 地平线快照。
    pub horizon: crate::Horizon,
    /// 插件来源（若由插件触发）。
    pub plugin: Option<String>,
    /// 远端主机（若涉及远程）。
    pub remote_host: Option<String>,
    /// 是否为导入数据（UnifyChat）。
    pub imported: bool,
    /// agent 标识（含 subagent）。
    pub agent_id: String,
    /// 因果是否可归因。OpaqueCall 为 false。
    pub opaque_causation: bool,
    /// 载荷（不得包含密钥、token 等敏感值；敏感值须先脱敏）。
    pub payload: serde_json::Value,
    /// 事件哈希链：前一事件哈希（防篡改）。
    pub prev_hash: String,
    /// 本事件哈希。
    pub hash: String,
}

impl RawEvent {
    pub fn new(
        event_type: EventType,
        session: impl Into<String>,
        correlation_id: impl Into<String>,
        payload: serde_json::Value,
    ) -> Self {
        let mode = Mode::Standard;
        Self {
            event_id: new_id(),
            event_type,
            ts_ms: chrono::Utc::now().timestamp_millis(),
            session: session.into(),
            correlation_id: correlation_id.into(),
            causation_id: new_id(),
            parent_span: None,
            mode,
            horizon: crate::Horizon::for_mode(mode),
            plugin: None,
            remote_host: None,
            imported: false,
            agent_id: "main".into(),
            opaque_causation: false,
            payload,
            prev_hash: String::new(),
            hash: String::new(),
        }
    }

    /// 从父因果上下文继承字段。
    pub fn inherit(mut self, ctx: &CausationContext) -> Self {
        self.correlation_id = ctx.correlation_id.clone();
        self.parent_span = Some(ctx.causation_id.clone());
        self.session = ctx.session.clone();
        self.mode = ctx.mode;
        self.horizon = crate::Horizon::for_mode(ctx.mode);
        self.agent_id = ctx.agent_id.clone();
        if let Some(p) = &ctx.plugin {
            self.plugin = Some(p.clone());
        }
        if let Some(h) = &ctx.remote_host {
            self.remote_host = Some(h.clone());
        }
        self
    }

    pub fn with_mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self.horizon = crate::Horizon::for_mode(mode);
        self
    }

    pub fn with_plugin(mut self, plugin: impl Into<String>) -> Self {
        self.plugin = Some(plugin.into());
        self
    }

    pub fn with_remote(mut self, host: impl Into<String>) -> Self {
        self.remote_host = Some(host.into());
        self
    }

    pub fn opaque(mut self) -> Self {
        self.opaque_causation = true;
        self
    }
}

/// 因果上下文：注入每次操作，保证因果传播不中断。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausationContext {
    pub correlation_id: String,
    pub causation_id: String,
    pub session: String,
    pub mode: Mode,
    pub agent_id: String,
    pub plugin: Option<String>,
    pub remote_host: Option<String>,
    /// 是否已跨越主机边界（remote_span）。
    pub remote_span: bool,
}

impl CausationContext {
    pub fn root(session: impl Into<String>, mode: Mode) -> Self {
        Self {
            correlation_id: crate::new_id(),
            causation_id: crate::new_id(),
            session: session.into(),
            mode,
            agent_id: "main".into(),
            plugin: None,
            remote_host: None,
            remote_span: false,
        }
    }

    /// 派生子上下文：继承 correlation_id，生成新的 causation_id，父 span 为当前 causation_id。
    pub fn child(&self) -> Self {
        Self {
            correlation_id: self.correlation_id.clone(),
            causation_id: crate::new_id(),
            session: self.session.clone(),
            mode: self.mode,
            agent_id: self.agent_id.clone(),
            plugin: self.plugin.clone(),
            remote_host: self.remote_host.clone(),
            remote_span: self.remote_span,
        }
    }

    pub fn for_plugin(mut self, plugin: impl Into<String>) -> Self {
        self.plugin = Some(plugin.into());
        self
    }

    pub fn for_remote(mut self, host: impl Into<String>) -> Self {
        self.remote_host = Some(host.into());
        self.remote_span = true;
        self
    }

    pub fn for_agent(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = agent_id.into();
        self
    }
}

impl Default for CausationContext {
    fn default() -> Self {
        Self::root("default", Mode::Standard)
    }
}

/// 因果图节点（索引层）。可由 RawEvent 重建。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalNode {
    pub event_id: String,
    pub event_type: EventType,
    pub causation_id: String,
    pub correlation_id: String,
    pub parent_span: Option<String>,
    pub session: String,
    pub ts_ms: i64,
    pub agent_id: String,
    pub plugin: Option<String>,
    pub remote_host: Option<String>,
    pub opaque_causation: bool,
    /// 是否被 tombstone 标记（视图层过滤）。
    pub tombstoned: bool,
    /// 是否已被脱敏（视图层）。
    pub redacted: bool,
}

impl From<&RawEvent> for CausalNode {
    fn from(e: &RawEvent) -> Self {
        Self {
            event_id: e.event_id.clone(),
            event_type: e.event_type.clone(),
            causation_id: e.causation_id.clone(),
            correlation_id: e.correlation_id.clone(),
            parent_span: e.parent_span.clone(),
            session: e.session.clone(),
            ts_ms: e.ts_ms,
            agent_id: e.agent_id.clone(),
            plugin: e.plugin.clone(),
            remote_host: e.remote_host.clone(),
            opaque_causation: e.opaque_causation,
            tombstoned: false,
            redacted: false,
        }
    }
}

/// 因果查询结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalQuery {
    pub correlation_id: Option<String>,
    pub session: Option<String>,
    pub event_type: Option<EventType>,
    pub agent_id: Option<String>,
    pub remote_host: Option<String>,
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub limit: usize,
    pub include_tombstoned: bool,
}

impl Default for CausalQuery {
    fn default() -> Self {
        Self {
            correlation_id: None,
            session: None,
            event_type: None,
            agent_id: None,
            remote_host: None,
            since_ms: None,
            until_ms: None,
            limit: 256,
            include_tombstoned: false,
        }
    }
}

/// 分叉类型：只读回放 / 沙箱回放（外部副作用必须 mock）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForkKind {
    ReadOnly,
    Sandbox,
}

/// 脱敏规则：字段级。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactionRule {
    pub field: String,
    pub replacement: String,
    pub pattern: Option<String>,
}

/// 保留策略。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPolicy {
    pub max_events: usize,
    pub max_age_days: u64,
    pub compact_after_days: u64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_events: 2_000_000,
            max_age_days: 365,
            compact_after_days: 90,
        }
    }
}

/// 计算事件哈希（链式为 prev_hash + 规范化 JSON）。
pub fn event_hash(prev_hash: &str, event: &RawEvent) -> String {
    use sha2::{Digest, Sha256};
    let mut canonical = event.clone();
    canonical.hash.clear();
    canonical.prev_hash.clear();
    let body = serde_json::to_vec(&canonical).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(&body);
    hex::encode(hasher.finalize())
}

/// 校验载荷不含明显敏感字段（key/token/password），用于写入前守卫。
///
/// [v0.6.0 High] 两路严格审查发现：原实现只查**键名**，把值当透明容器。
/// `echo({"text":"sk-live-..."})` 或 `fs.read` 的文件内容因此明文入账，
/// `ledger/query` 可回读。现增加**值级模式扫描**（即使键名无害），并保留键名检查。
pub fn assert_no_secrets(payload: &serde_json::Value) -> Result<()> {
    fn walk(v: &serde_json::Value, path: &str) -> Result<()> {
        match v {
            serde_json::Value::Object(map) => {
                for (k, val) in map {
                    // [v0.16.0] 键名判定复用 is_sensitive_key，避免与
                    // ledger_safe_view 的掩码逻辑各自维护一份清单而漂移。
                    if is_sensitive_key(k) {
                        return Err(PexusError::Contract(format!(
                            "载荷字段疑似敏感值，必须先脱敏: {path}.{k}"
                        )));
                    }
                    walk(val, &format!("{path}.{k}"))?;
                }
                Ok(())
            }
            serde_json::Value::Array(arr) => {
                for (i, val) in arr.iter().enumerate() {
                    walk(val, &format!("{path}[{i}]"))?;
                }
                Ok(())
            }
            serde_json::Value::String(s) => {
                if contains_secret_value(s) {
                    return Err(PexusError::Contract(format!(
                        "载荷值疑似密钥/令牌，必须先脱敏: {path}"
                    )));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    walk(payload, "$")
}

/// 值级敏感模式检测：即使键名无害（如 text/note/cmd），也能识别常见密钥/令牌。
/// 采用保守策略——宁可误报要求脱敏，也不让明文密钥进入不可篡改账本。
pub fn contains_secret_value(s: &str) -> bool {
    // 常见 API Key / token 前缀。
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "ASIA",
        "AIza",
        "sk-ant-",
        "sk-proj-",
    ];
    for p in PREFIXES {
        if let Some(pos) = s.find(p) {
            let rest = &s[pos + p.len()..];
            if rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .count()
                >= 16
            {
                return true;
            }
        }
    }
    // Bearer <token> 形式。
    let lower = s.to_ascii_lowercase();
    for marker in [
        "bearer ",
        "authorization:",
        "api_key=",
        "apikey=",
        "password=",
        "passwd=",
    ] {
        if let Some(pos) = lower.find(marker) {
            let rest = s[pos + marker.len()..].trim_start();
            if rest.chars().take_while(|c| !c.is_whitespace()).count() >= 8 {
                return true;
            }
        }
    }
    // PEM 私钥块。
    if s.contains("-----BEGIN ") && s.contains("PRIVATE KEY-----") {
        return true;
    }
    false
}

/// 敏感键名判定：与 `assert_no_secrets` 共用同一份清单，避免两处语义漂移。
///
/// [v0.16.0 Medium] 键名本身命中敏感清单时，若只对**值**脱敏，键名仍会留在
/// 账本载荷里 → `assert_no_secrets` 在提交前按键名误报 → 工具已执行但
/// 账本提交失败（审计降级），数据链断裂。例：工具正常返回
/// `{"access_token": "..."}` 即触发。
pub fn is_sensitive_key(key: &str) -> bool {
    const SENSITIVE: &[&str] = &["api_key", "token", "password", "secret", "authorization"];
    let key = key.to_ascii_lowercase();
    SENSITIVE.iter().any(|s| key.contains(s))
}

/// 生成账本安全的参数摘要：只保留键名、值类型与 12 位短哈希，绝不写入明文值。
///
/// [v0.6.0 High] MCP 安全最佳实践：审计日志应避免存原始参数值（可能含密钥/PII）。
/// 短哈希保留「前后是否变化」的可审计性，同时无法还原原文。
pub fn ledger_safe_view(value: &serde_json::Value) -> serde_json::Value {
    fn short_hash(s: &str) -> String {
        use sha2::{Digest, Sha256};
        let full = hex::encode(Sha256::digest(s.as_bytes()));
        full[..12].to_string()
    }
    fn scrub(v: &serde_json::Value) -> serde_json::Value {
        match v {
            serde_json::Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (k, val) in map {
                    // [v0.16.0 Medium] 敏感键名一并掩码：只脱敏值而保留
                    // "access_token" 这类键名，会让提交前的 assert_no_secrets
                    // 按键名误报 → 工具已执行但账本提交失败（审计降级）。
                    // 掩码后键名不含任何敏感子串（否则 assert_no_secrets 仍命中），
                    // 但保留原键名的 12 位短哈希，审计仍可区分不同字段。
                    let key = if is_sensitive_key(k) {
                        format!("sensitive#{}", short_hash(k))
                    } else {
                        k.clone()
                    };
                    out.insert(key, scrub(val));
                }
                serde_json::Value::Object(out)
            }
            serde_json::Value::Array(arr) => {
                serde_json::Value::Array(arr.iter().map(scrub).collect())
            }
            serde_json::Value::String(s) => serde_json::json!({
                "type": "string", "sha256_12": short_hash(s), "len": s.len()
            }),
            serde_json::Value::Number(n) => {
                serde_json::json!({"type": "number", "len": n.to_string().len()})
            }
            serde_json::Value::Bool(_) => serde_json::json!({"type": "bool"}),
            serde_json::Value::Null => serde_json::json!({"type": "null"}),
        }
    }
    scrub(value)
}

/// 事件类型解析（供 CLI / 查询使用）。
pub fn parse_event_type(s: &str) -> Result<EventType> {
    serde_json::from_value::<EventType>(serde_json::Value::String(s.to_string()))
        .map_err(|_| PexusError::Config(format!("未知事件类型: {s}")))
}

/// 事件类型字符串列表（供文档/CLI 补全）。
pub fn all_event_types() -> Vec<&'static str> {
    vec![
        "tool_call",
        "plugin_mount",
        "skill_invoke",
        "forge_draft",
        "approval",
        "mode_switch",
        "opaque_call",
        "redaction",
        "tombstone",
        "merge",
        "guide_load",
        "tool_catalog_search",
        "tool_enable",
        "subagent_spawn",
        "subagent_result",
        "subagent_cancel",
        "ask_request",
        "ask_response",
        "model_probe",
        "benchmark_run",
        "benchmark_result",
        "unifychat_import",
        "unifychat_sync",
        "remote_connect",
        "remote_exec",
        "remote_disconnect",
        "remote_sync",
        "config_change",
        "plugin_crash",
        "halt",
        "guide_refresh",
        "plugin_unmount",
        "policy_denied",
    ]
}

/// 将多个事件按 correlation_id 分组，用于因果链展示。
pub fn group_by_correlation(events: &[CausalNode]) -> BTreeMap<String, Vec<&CausalNode>> {
    let mut out: BTreeMap<String, Vec<&CausalNode>> = BTreeMap::new();
    for e in events {
        out.entry(e.correlation_id.clone()).or_default().push(e);
    }
    for v in out.values_mut() {
        v.sort_by_key(|n| n.ts_ms);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn causation_child_keeps_correlation() {
        let ctx = CausationContext::root("s1", Mode::Ptc);
        let child = ctx.child();
        assert_eq!(child.correlation_id, ctx.correlation_id);
        assert_ne!(child.causation_id, ctx.causation_id);
        assert_eq!(child.session, "s1");
        assert_eq!(child.mode, Mode::Ptc);
    }

    #[test]
    fn hash_chain_detects_change() {
        let e1 = RawEvent::new(EventType::ToolCall, "s", "c", serde_json::json!({"a": 1}));
        let h1 = event_hash("", &e1);
        let mut e2 = e1.clone();
        e2.payload = serde_json::json!({"a": 2});
        assert_ne!(h1, event_hash("", &e2));
    }

    #[test]
    fn secret_guard() {
        assert!(assert_no_secrets(&serde_json::json!({"ok": 1})).is_ok());
        assert!(assert_no_secrets(&serde_json::json!({"api_key": "x"})).is_err());
    }

    /// [v0.6.0 High] 键名无害但值为密钥时也必须被拒绝。
    #[test]
    fn secret_guard_scans_values_not_only_keys() {
        // text/note/cmd 都是无害键名，但值是密钥/令牌。
        assert!(assert_no_secrets(&serde_json::json!({
            "text": "sk-live-AbCdEf0123456789XYZ"
        }))
        .is_err());
        assert!(assert_no_secrets(&serde_json::json!({
            "note": "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9xxxx"
        }))
        .is_err());
        assert!(assert_no_secrets(&serde_json::json!({
            "cmd": "curl -H 'api_key=abcdefgh12345678'"
        }))
        .is_err());
        assert!(assert_no_secrets(&serde_json::json!({
            "pem": "-----BEGIN RSA PRIVATE KEY-----MIIE..."
        }))
        .is_err());
        // 普通文本不应误报。
        assert!(assert_no_secrets(&serde_json::json!({
            "text": "hello world, 今日天气不错"
        }))
        .is_ok());
    }

    /// [v0.6.0 High] 账本视图不得含明文，且相同输入哈希稳定、不同输入哈希不同。
    #[test]
    fn ledger_safe_view_never_leaks_plaintext() {
        let payload = serde_json::json!({
            "text": "sk-live-AbCdEf0123456789XYZ",
            "nested": {"password_text": "topsecret-value-1234"},
            "arr": ["ghp_abcdefghijklmnop1234", 42]
        });
        let safe = ledger_safe_view(&payload);
        let json = serde_json::to_string(&safe).unwrap();
        assert!(!json.contains("sk-live"), "明文密钥泄露: {json}");
        assert!(!json.contains("topsecret"), "明文密码泄露: {json}");
        assert!(!json.contains("ghp_"), "明文令牌泄露: {json}");
        // 可审计性：键名保留，哈希稳定。
        assert_eq!(
            safe["text"]["sha256_12"],
            ledger_safe_view(&payload)["text"]["sha256_12"]
        );
        let changed = serde_json::json!({"text": "different-value"});
        assert_ne!(
            safe["text"]["sha256_12"],
            ledger_safe_view(&changed)["text"]["sha256_12"]
        );
    }
}
