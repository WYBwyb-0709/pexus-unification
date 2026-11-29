//! 权限与策略模型（§9.2 / §9.4）。

use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::{PexusError, Result};

/// 权限维度。字符串形式为规范化格式，例如 `fs:read:${workspace_root}`。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Permission(String);

impl Permission {
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let raw = raw.into();
        let p = Self::parse(&raw)?;
        Ok(p)
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(PexusError::Config("权限不能为空".into()));
        }
        let parts: Vec<&str> = s.splitn(2, ':').collect();
        let valid_heads = [
            "fs",
            "shell",
            "net",
            "screen",
            "keyboard",
            "mouse",
            "clipboard",
            "process",
            "opaque",
            "subagent",
            "model",
            "ask",
            "benchmark",
            "probe",
            "remote",
            "unifychat",
        ];
        if parts.len() < 2 || !valid_heads.contains(&parts[0]) {
            return Err(PexusError::Config(format!("非法权限: {s}")));
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn namespace(&self) -> &str {
        self.0.split(':').next().unwrap_or("")
    }

    /// 是否为高风险权限维度。
    pub fn is_high_risk(&self) -> bool {
        matches!(
            self.namespace(),
            "opaque" | "process" | "screen" | "keyboard" | "mouse" | "subagent"
        ) || self.0.starts_with("remote:exec")
            || self.0.starts_with("fs:write")
            || self.0.starts_with("shell")
    }

    /// 是否为只读权限。
    pub fn is_read_only(&self) -> bool {
        self.0.starts_with("fs:read")
            || self.0.starts_with("net:")
            || self.0.starts_with("model:")
            || self.0.starts_with("probe:")
    }

    /// 路径规范化：绝对化、禁止 `..`、拒绝符号链接逃逸（由调用方提供 root）。
    pub fn normalized_path(root: &Path, path: &str) -> Result<String> {
        if path.contains("..") {
            return Err(PexusError::Permission(format!("路径禁止 ..: {path}")));
        }
        let candidate = if Path::new(path).is_absolute() {
            Path::new(path).to_path_buf()
        } else {
            root.join(path)
        };
        let normalized = candidate
            .components()
            .fold(std::path::PathBuf::new(), |mut acc, c| {
                use std::path::Component::*;
                match c {
                    RootDir => acc.push("/"),
                    Normal(x) => acc.push(x),
                    CurDir => {}
                    ParentDir => {
                        acc.pop();
                    }
                    Prefix(x) => acc.push(x.as_os_str()),
                }
                acc
            });
        let root_norm = root
            .components()
            .fold(std::path::PathBuf::new(), |mut acc, c| {
                use std::path::Component::*;
                match c {
                    RootDir => acc.push("/"),
                    Normal(x) => acc.push(x),
                    CurDir => {}
                    ParentDir => {
                        acc.pop();
                    }
                    Prefix(x) => acc.push(x.as_os_str()),
                }
                acc
            });
        if !normalized.starts_with(&root_norm) {
            return Err(PexusError::Permission(format!("路径逃逸根目录: {path}")));
        }
        Ok(normalized.to_string_lossy().to_string())
    }
}

impl std::fmt::Display for Permission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 策略决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Deny,
    Ask,
}

impl Decision {
    /// 冲突合并：以更严格者为准。`Ask` 严格于 `Allow`，`Deny` 严格于两者。
    pub fn strictest(self, other: Self) -> Self {
        use Decision::*;
        match (self, other) {
            (Deny, _) | (_, Deny) => Deny,
            (Ask, _) | (_, Ask) => Ask,
            (Allow, Allow) => Allow,
        }
    }
}

/// 策略规则。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyRule {
    pub id: String,
    /// 权限模式（glob，如 `fs:read:*`）。
    pub permission_pattern: String,
    pub decision: Decision,
    /// 可选：仅对某些插件/模式/会话生效。
    pub plugin: Option<String>,
    pub mode: Option<crate::Mode>,
    pub session: Option<String>,
    pub reason: String,
    /// 是否永久（写入配置）。
    pub permanent: bool,
}

impl PolicyRule {
    pub fn matches(
        &self,
        perm: &str,
        plugin: Option<&str>,
        mode: crate::Mode,
        session: &str,
    ) -> bool {
        if !glob_match(&self.permission_pattern, perm) {
            return false;
        }
        if let Some(p) = &self.plugin {
            if Some(p.as_str()) != plugin {
                return false;
            }
        }
        if let Some(m) = self.mode {
            if m != mode {
                return false;
            }
        }
        if let Some(s) = &self.session {
            if s != session {
                return false;
            }
        }
        true
    }
}

/// 轻量 glob 匹配：`*` 匹配任意字符，`?` 匹配单字符。
pub fn glob_match(pattern: &str, text: &str) -> bool {
    fn inner(p: &[u8], t: &[u8]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            b'*' => inner(&p[1..], t) || (!t.is_empty() && inner(p, &t[1..])),
            b'?' => !t.is_empty() && inner(&p[1..], &t[1..]),
            c => !t.is_empty() && c == t[0] && inner(&p[1..], &t[1..]),
        }
    }
    inner(pattern.as_bytes(), text.as_bytes())
}

/// 审批请求（Policy 的 Ask 决策转交 Ask 服务）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub permission: Permission,
    pub reason: String,
    pub correlation_id: String,
    pub session: String,
    pub risk_note: Option<String>,
}

/// 审批响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalResponse {
    pub id: String,
    pub approved: bool,
    pub decided_by: String,
    pub at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_strictest() {
        assert_eq!(Decision::Allow.strictest(Decision::Ask), Decision::Ask);
        assert_eq!(Decision::Ask.strictest(Decision::Deny), Decision::Deny);
        assert_eq!(Decision::Allow.strictest(Decision::Allow), Decision::Allow);
    }

    #[test]
    fn permission_parse_and_risk() {
        let p = Permission::new("fs:read:${workspace_root}").unwrap();
        assert!(p.is_read_only());
        assert!(!p.is_high_risk());
        let w = Permission::new("fs:write:/tmp/x").unwrap();
        assert!(w.is_high_risk());
        assert!(Permission::new("bogus").is_err());
    }

    #[test]
    fn glob() {
        assert!(glob_match("fs:read:*", "fs:read:${workspace_root}"));
        assert!(glob_match("remote:ssh:*", "remote:ssh:dev-box"));
        assert!(!glob_match("fs:read:*", "fs:write:/tmp"));
    }

    #[test]
    fn path_normalization_blocks_traversal() {
        assert!(Permission::normalized_path(Path::new("/work"), "../etc/passwd").is_err());
        assert_eq!(
            Permission::normalized_path(Path::new("/work"), "sub/file").unwrap(),
            "/work/sub/file"
        );
    }
}
