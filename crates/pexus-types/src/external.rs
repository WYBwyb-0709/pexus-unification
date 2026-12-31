//! 外部接入契约：模型接入、远端 SSH、UnifyChat（§13 / §15 / §16）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{Permission, PexusError, Result};

// ---------- 模型 ----------

/// Provider 配置。凭证只存 keyring 引用，不直接存值。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProvider {
    pub id: String,
    pub base_url: String,
    pub api_key_ref: Option<String>,
    pub models: Vec<String>,
    pub allowed: bool,
    /// 是否支持"仅探测不扣费"。
    #[serde(default)]
    pub free_probe: bool,
}

/// 探测失败分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeFailure {
    Network,
    Dns,
    Tls,
    Auth,
    Quota,
    ModelNotFound,
    Protocol,
    ContentFilter,
    Timeout,
}

impl ProbeFailure {
    pub fn from_status(status: u16, body: &str) -> Self {
        match status {
            401 | 403 => ProbeFailure::Auth,
            404 => ProbeFailure::ModelNotFound,
            429 => ProbeFailure::Quota,
            400 => {
                if body.to_ascii_lowercase().contains("filter") {
                    ProbeFailure::ContentFilter
                } else {
                    ProbeFailure::Protocol
                }
            }
            _ => ProbeFailure::Protocol,
        }
    }

    /// 响应体级失败识别。
    ///
    /// 部分网关（实测 Pollinations）对额度不足、模型非法等软失败返回 HTTP 200，
    /// 仅在 JSON body 中给出提示。只按状态码判定会把这类响应误判为成功，
    /// 进而把一个不可用的模型设为默认。
    ///
    /// 分类顺序：先解析结构化错误字段（error.code/type/message、detail、message），
    /// 再做全文关键词兜底；非 2xx 状态码必须给出明确失败。
    pub fn from_body(status: u16, body: &str) -> Option<Self> {
        // 1) 结构化字段：不同网关的错误对象形状不同，逐层取文本后统一分类。
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
            let mut signal = String::new();
            for container in ["error", "errors", "detail", "message"] {
                if let Some(node) = value.get(container) {
                    match node {
                        serde_json::Value::String(s) => signal.push_str(s),
                        serde_json::Value::Object(_) => {
                            for field in ["code", "type", "status", "message", "reason"] {
                                if let Some(s) = node.get(field).and_then(|v| v.as_str()) {
                                    signal.push(' ');
                                    signal.push_str(s);
                                }
                            }
                        }
                        serde_json::Value::Array(items) => {
                            for item in items {
                                if let Some(s) = item.as_str() {
                                    signal.push(' ');
                                    signal.push_str(s);
                                } else if let Some(s) = item.get("message").and_then(|v| v.as_str())
                                {
                                    signal.push(' ');
                                    signal.push_str(s);
                                }
                            }
                        }
                        _ => {}
                    }
                    signal.push(' ');
                }
            }
            if !signal.trim().is_empty() {
                if let Some(failure) = Self::from_text(&signal.to_ascii_lowercase()) {
                    return Some(failure);
                }
            }
        }

        // 2) 全文关键词兜底。
        if let Some(failure) = Self::from_text(&body.to_ascii_lowercase()) {
            return Some(failure);
        }

        // 3) 空响应与所有非 2xx 都必须产生明确失败，204/3xx/空 body 不能静默通过。
        if body.trim().is_empty() {
            return Some(ProbeFailure::Protocol);
        }
        if !(200..300).contains(&status) {
            return Some(Self::from_status(status, body));
        }
        if body.to_ascii_lowercase().contains("\"error\"") {
            return Some(ProbeFailure::Protocol);
        }
        None
    }

    fn from_text(lower: &str) -> Option<Self> {
        if lower.contains("doesn't have enough credits")
            || lower.contains("not enough credits")
            || lower.contains("insufficient credits")
            || lower.contains("insufficient balance")
            || lower.contains("insufficient_quota")
            || lower.contains("please top up")
            || lower.contains("free tier")
            || lower.contains("quota exceeded")
        {
            return Some(ProbeFailure::Quota);
        }
        if lower.contains("invalid model")
            || lower.contains("unknown model")
            || lower.contains("model_not_found")
        {
            return Some(ProbeFailure::ModelNotFound);
        }
        if lower.contains("invalid api key")
            || lower.contains("invalid_api_key")
            || lower.contains("unauthorized")
            || lower.contains("authentication failed")
        {
            return Some(ProbeFailure::Auth);
        }
        if lower.contains("rate limit") || lower.contains("too many requests") {
            return Some(ProbeFailure::Quota);
        }
        // 注意：成功的 OpenAI 响应也带 content_filter_results（全部 false），
        // 不能只凭字段名判定；必须看实际过滤结果或明确的错误描述。
        if lower.contains("content filter")
            || lower.contains("\"filtered\":true")
            || lower.contains("\"filtered\": true")
            || lower.contains("\"flagged\":true")
            || lower.contains("\"flagged\": true")
        {
            return Some(ProbeFailure::ContentFilter);
        }
        None
    }
}

/// 探测结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub provider: String,
    pub model: String,
    pub ok: bool,
    pub http_status: Option<u16>,
    pub latency_ms: u64,
    pub estimated_tokens: u64,
    pub billing_headers: BTreeMap<String, String>,
    pub failure: Option<ProbeFailure>,
    pub probed_at_ms: i64,
    pub from_cache: bool,
    pub note: Option<String>,
}

/// 模型引用：provider:model。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

impl ModelRef {
    pub fn parse(s: &str) -> Result<Self> {
        let mut it = s.splitn(2, ':');
        let provider = it.next().unwrap_or("").trim();
        let model = it.next().unwrap_or("").trim();
        if provider.is_empty() || model.is_empty() {
            return Err(PexusError::Config(format!("非法模型引用: {s}")));
        }
        Ok(Self {
            provider: provider.into(),
            model: model.into(),
        })
    }
    pub fn as_str(&self) -> String {
        format!("{}:{}", self.provider, self.model)
    }
}

// ---------- 真实推理 ----------

/// 对话消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// 推理请求。固定工具为空，避免模型在探测/直连场景中隐式获得能力。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

impl ChatRequest {
    pub fn new(model: impl Into<String>, messages: Vec<ChatMessage>) -> Self {
        Self {
            model: model.into(),
            messages,
            max_tokens: None,
            temperature: None,
        }
    }
}

/// Token 用量。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

/// 推理响应。保留原始模型 id 与 finish_reason，便于账本审计。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub provider: String,
    pub model: String,
    pub served_model: String,
    pub content: String,
    pub reasoning: Option<String>,
    pub finish_reason: String,
    pub usage: ChatUsage,
    pub latency_ms: u64,
    pub http_status: u16,
    pub probed_at_ms: i64,
}

// ---------- 远端 SSH ----------

/// 远端主机配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteTarget {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// 认证方法：key / password（后者默认禁用）。
    #[serde(default = "default_auth_method")]
    pub auth_method: String,
    pub key_ref: Option<String>,
    pub known_hosts: String,
    pub strict_host_key: bool,
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    pub allow_agent_forwarding: bool,
    pub allow_port_forwarding: bool,
    pub workspace_root: String,
    pub sync_ledger: bool,
}

fn default_auth_method() -> String {
    "key".into()
}

impl RemoteTarget {
    pub fn validate(&self) -> Result<()> {
        if self.auth_method != "key" && self.auth_method != "password" {
            return Err(PexusError::Config(
                "auth_method 必须为 key 或 password".into(),
            ));
        }
        if self.auth_method == "key" && self.key_ref.is_none() {
            return Err(PexusError::Config("密钥认证必须提供 key_ref".into()));
        }
        if self.strict_host_key && self.known_hosts.trim().is_empty() {
            return Err(PexusError::Config(
                "严格 host key 校验需要 known_hosts".into(),
            ));
        }
        Ok(())
    }

    /// 命令白名单校验。[v0.13.0 Critical] 旧版只比首 token，
    /// `git status; id` 首 token 仍是 git，shell 却会执行 id——白名单形同虚设。
    /// 现在：① 拒绝 shell 元字符与换行/控制符（fail-closed）；
    /// ② 仍校验首 token 在白名单内。
    ///
    /// [v0.16.0 Critical] 参数级注入绕过：仅校验首 token 时，白名单内的
    /// 多用途解释器可自���注入任意代码：
    /// - `git -c alias.zz=!id zz` → git 用 shell 执行 `!id`（`=`/`!` 非元字符）；
    /// - `python -c 'import os'`、`awk 'BEGIN{system("id")}'`、`find -exec`、
    ///   `ssh host cmd`、`tar --checkpoint-action=exec=...` 同理。
    /// 这些命令首 token 仍在白名单内，却能执行任意代码 → 白名单形同虚设。
    ///
    /// 修复：白名单项支持**参数级前缀**（`git status` 精确匹配整条命令），
    /// 并对已知可注入配置的参数（`-c/--config/-exec/--exec-path/...`）一律拒绝。
    /// 未能匹配到参数级前缀、且命令含被拒参数时，一律 fail-closed 拒绝。
    pub fn command_allowed(&self, command: &str) -> bool {
        // shell 元字符：命令分隔、重定向、管道、替换、引用逃逸、换行、控制符。
        const SHELL_META: &[&str] = &[
            ";", "|", "&", "$", "<", ">", "`", "\"", "'", "\n", "\r", "\t", "\\",
        ];
        if command
            .bytes()
            .any(|b| SHELL_META.iter().any(|m| m.as_bytes() == &[b]) || b.is_ascii_control())
        {
            return false;
        }
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.allowed_commands.is_empty() {
            return false;
        }
        // [v0.16.0 Critical] 可注入配置的解释器参数：这些参数让白名单命令
        // 具备执行任意代码的能力，一律拒绝（fail-closed）。
        const DANGEROUS_ARGS: &[&str] = &[
            "-c",
            "--config",
            "--config-env",
            "--exec-path",
            "--upload-pack",
            "--receive-pack",
            "-exec",
            "-execdir",
            "-ok",
            "-okdir",
            "--checkpoint-action",
            "--to-command",
            "--output-fd",
            "--script",
        ];
        for tok in trimmed.split_whitespace() {
            // [v0.17.0 High] 参数形态必须归一化后再比对，否则
            // `git --exec-path=/tmp/evil`、`--config-env=K=V`、`find -execdir id +`
            // 都能绕过精确 token 匹配（v0.16 的拦截只覆盖独立 token）。
            let opt = tok.split('=').next().unwrap_or(tok);
            if DANGEROUS_ARGS.iter().any(|d| opt == *d) {
                return false;
            }
            // 短选项与参数粘连：`-cprint(1)` / `-cimport os` 等价于 `-c ...`。
            if DANGEROUS_ARGS
                .iter()
                .any(|d| d.len() == 2 && opt.len() > 2 && opt.starts_with(d))
            {
                return false;
            }
            // `alias.x=!cmd` / `x=!cmd` 形式的内联配置同样可执行 shell。
            if tok.contains('=') && tok.contains('!') {
                return false;
            }
        }
        let head = trimmed.split_whitespace().next().unwrap_or("");
        // 参数级白名单：白名单里存在多词条目（如 "git status"）时，它表示
        // "该命令族只允许这些子命令"——首 token 与该条目同族的其他可执行文件
        // 不得放行。族外的单条目（如 "ls"）仍按首 token 放行。
        let scoped: Vec<&String> = self
            .allowed_commands
            .iter()
            .filter(|c| c.split_whitespace().count() > 1)
            .collect();
        if !scoped.is_empty() {
            let in_scoped_family = scoped
                .iter()
                .any(|c| c.split_whitespace().next() == Some(head));
            if in_scoped_family {
                // 同族：只允许匹配到某个多词条目前缀的命令。
                return scoped.iter().any(|c| {
                    let c = c.trim();
                    trimmed == c || trimmed.starts_with(&format!("{c} "))
                });
            }
        }
        self.allowed_commands.iter().any(|c| c == head)
    }
}

/// 远程执行结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteExecResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub truncated: bool,
    pub remote_host: String,
}

/// 文件同步方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncDirection {
    Push,
    Pull,
    Both,
}

impl SyncDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            SyncDirection::Push => "push",
            SyncDirection::Pull => "pull",
            SyncDirection::Both => "both",
        }
    }
}

// ---------- UnifyChat ----------

/// 导入来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatSource {
    Dsh,
    Workbuddy,
    Codebuddy,
    Trae,
    Opencode,
    Cloud,
}

impl ChatSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ChatSource::Dsh => "dsh",
            ChatSource::Workbuddy => "workbuddy",
            ChatSource::Codebuddy => "codebuddy",
            ChatSource::Trae => "trae",
            ChatSource::Opencode => "opencode",
            ChatSource::Cloud => "cloud",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dsh" => Some(ChatSource::Dsh),
            "workbuddy" => Some(ChatSource::Workbuddy),
            "codebuddy" => Some(ChatSource::Codebuddy),
            "trae" => Some(ChatSource::Trae),
            "opencode" => Some(ChatSource::Opencode),
            "cloud" => Some(ChatSource::Cloud),
            _ => None,
        }
    }
}

/// 导入消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedMessage {
    pub role: String,
    pub content: String,
    pub timestamp: i64,
    pub tool_calls: Option<Vec<serde_json::Value>>,
    pub attachments: Option<Vec<Attachment>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub ref_: String,
}

/// 导入会话。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedConversation {
    pub id: String,
    pub source: ChatSource,
    pub source_id: String,
    pub title: Option<String>,
    /// 协作项目名（WorkBuddy/CodeBuddy 生态的 projectName）。
    #[serde(default)]
    pub project_name: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub messages: Vec<ImportedMessage>,
    pub hash: String,
    pub imported_at: i64,
    pub redacted: bool,
}

impl ImportedConversation {
    pub fn dedup_key(&self) -> String {
        format!("{}:{}:{}", self.source.as_str(), self.source_id, self.hash)
    }

    /// 计算内容哈希（用于去重与版本链）。
    /// 逐字段增量哈希，避免为计算哈希深拷贝整段对话正文（大文件导入的内存峰值）。
    pub fn compute_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        fn feed(h: &mut Sha256, tag: u8, bytes: &[u8]) {
            h.update([tag]);
            h.update((bytes.len() as u64).to_be_bytes());
            h.update(bytes);
        }
        fn feed_opt(h: &mut Sha256, opt: Option<&str>, tag: u8) {
            match opt {
                Some(s) => feed(h, tag, s.as_bytes()),
                None => h.update([0]),
            }
        }
        let mut h = Sha256::new();
        feed(&mut h, 1, self.source.as_str().as_bytes());
        feed(&mut h, 2, self.source_id.as_bytes());
        feed_opt(&mut h, self.title.as_deref(), 3);
        feed_opt(&mut h, self.project_name.as_deref(), 4);
        h.update(self.created_at.to_be_bytes());
        h.update(self.updated_at.to_be_bytes());
        h.update((self.messages.len() as u64).to_be_bytes());
        for m in &self.messages {
            feed(&mut h, 5, m.role.as_bytes());
            feed(&mut h, 6, m.content.as_bytes());
            h.update(m.timestamp.to_be_bytes());
            h.update([if m.tool_calls.is_some() { 1 } else { 0 }]);
            if let Some(tc) = &m.tool_calls {
                feed(&mut h, 7, &serde_json::to_vec(tc).unwrap_or_default());
            }
            h.update([if m.attachments.is_some() { 1 } else { 0 }]);
            if let Some(at) = &m.attachments {
                feed(&mut h, 8, &serde_json::to_vec(at).unwrap_or_default());
            }
        }
        h.update([if self.redacted { 1 } else { 0 }]);
        hex::encode(h.finalize())
    }
}

/// 导入预览。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportPreview {
    pub source: ChatSource,
    pub path: String,
    pub conversation_count: usize,
    pub message_count: usize,
    pub time_range: Option<(i64, i64)>,
    pub sensitive_fields: Vec<String>,
    pub already_imported: usize,
}

/// 增量同步水位线。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncWatermark {
    pub source: ChatSource,
    pub last_sync_at: i64,
    pub cursor: Option<String>,
}

// ---------- 通用 ----------

/// 主机配置权限引用（供 Policy 使用）。
pub fn remote_permissions(target: &RemoteTarget) -> Vec<Permission> {
    let mut out = vec![];
    out.push(Permission::new(format!("remote:ssh:{}", target.id)).unwrap());
    out.push(Permission::new(format!("remote:exec:{}", target.id)).unwrap());
    out.push(Permission::new(format!("remote:file:{}", target.id)).unwrap());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ref_parse() {
        let m = ModelRef::parse("deepseek:deepseek-chat").unwrap();
        assert_eq!(m.as_str(), "deepseek:deepseek-chat");
        assert!(ModelRef::parse("nocolon").is_err());
    }

    #[test]
    fn remote_target_validation() {
        let t = RemoteTarget {
            id: "dev".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth_method: "key".into(),
            key_ref: Some("keyring://x".into()),
            known_hosts: "~/.ssh/known_hosts".into(),
            strict_host_key: true,
            allowed_commands: vec!["git".into()],
            allow_agent_forwarding: false,
            allow_port_forwarding: false,
            workspace_root: "/w".into(),
            sync_ledger: true,
        };
        assert!(t.validate().is_ok());
        assert!(t.command_allowed("git status"));
        assert!(!t.command_allowed("sudo rm"));
    }

    /// [v0.13.0 Critical] 白名单只比首 token 使元字符注入绕过门禁：
    /// `git status; id` 的首 token 仍是 git，但 shell 会执行 id。
    /// `command_allowed` 必须拒绝任何 shell 元字符/换行/控制符。
    #[test]
    fn command_allowlist_rejects_shell_metacharacters() {
        let t = RemoteTarget {
            id: "dev".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth_method: "key".into(),
            key_ref: Some("keyring://x".into()),
            known_hosts: "~/.ssh/known_hosts".into(),
            strict_host_key: true,
            allowed_commands: vec!["git".into()],
            allow_agent_forwarding: false,
            allow_port_forwarding: false,
            workspace_root: "/w".into(),
            sync_ledger: true,
        };
        assert!(t.command_allowed("git status --short"));
        for bad in [
            "git status; id",
            "git status && curl evil",
            "git status | sh",
            "git `id`",
            "git $(id)",
            "git\nid",
            "git status > /tmp/x",
            "git status & id",
            "git \"id\"",
            "git 'id'",
        ] {
            assert!(!t.command_allowed(bad), "应拒绝: {bad:?}");
        }
    }

    /// [v0.16.0 Critical] 白名单只比首 token 时，白名单内的多用途解释器
    /// 可用参数自注入任意代码（`=`/`!` 不是 shell 元字符）：
    /// `git -c alias.zz=!id zz` 会让 git 用 shell 执行 `!id`。
    /// 必须拒绝可注入配置的解释器参数。
    #[test]
    fn command_allowlist_rejects_interpreter_arg_injection() {
        let t = RemoteTarget {
            id: "dev".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth_method: "key".into(),
            key_ref: Some("keyring://x".into()),
            known_hosts: "~/.ssh/known_hosts".into(),
            strict_host_key: true,
            allowed_commands: vec!["git".into(), "python".into(), "find".into()],
            allow_agent_forwarding: false,
            allow_port_forwarding: false,
            workspace_root: "/w".into(),
            sync_ledger: true,
        };
        for bad in [
            "git -c alias.zz=!id zz",
            "git --config core.pager=!id log",
            "python -c import os",
            "python -c print(1)",
            "find . -exec id",
            "git -c core.sshCommand=!id",
            // [v0.17.0 High] `--opt=value` 形态与 -execdir 曾绕过精确 token 匹配。
            "git --exec-path=/tmp/evil status",
            "git --upload-pack=/tmp/evil status",
            "git --receive-pack=/tmp/evil status",
            "git --config-env=core.pager=!id log",
            "git --checkpoint-action=exec=sh status",
            "find . -execdir id +",
            "find . -ok id +",
            "find . -okdir id +",
            "python -cimport os",
            "tar --to-command=sh -xf a.tar",
        ] {
            assert!(!t.command_allowed(bad), "应拒绝参数注入: {bad:?}");
        }
        // 正常命令仍须放行。
        assert!(t.command_allowed("git status"));
        assert!(t.command_allowed("git log --oneline"));
        assert!(t.command_allowed("find . -name x"));
    }

    /// [v0.16.0] 参数级白名单：配置了 "git status" 这类前缀条目时，
    /// 只放行该前缀及其子命令，不放行白名单里的其他可执行文件。
    #[test]
    fn command_allowlist_supports_argument_level_entries() {
        let t = RemoteTarget {
            id: "dev".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth_method: "key".into(),
            key_ref: Some("keyring://x".into()),
            known_hosts: "~/.ssh/known_hosts".into(),
            strict_host_key: true,
            allowed_commands: vec!["git status".into(), "ls".into()],
            allow_agent_forwarding: false,
            allow_port_forwarding: false,
            workspace_root: "/w".into(),
            sync_ledger: true,
        };
        assert!(t.command_allowed("git status"));
        assert!(t.command_allowed("git status --short"));
        assert!(t.command_allowed("ls"));
        // 白名单未列出的可执行文件不得放行。
        assert!(!t.command_allowed("cat /etc/passwd"));
        assert!(!t.command_allowed("rm -rf /"));
    }

    #[test]
    fn import_dedup() {
        let c = ImportedConversation {
            id: "1".into(),
            source: ChatSource::Trae,
            source_id: "abc".into(),
            title: None,
            project_name: None,
            created_at: 0,
            updated_at: 0,
            messages: vec![],
            hash: "h".into(),
            imported_at: 0,
            redacted: true,
        };
        assert_eq!(c.dedup_key(), "trae:abc:h");
    }
}
