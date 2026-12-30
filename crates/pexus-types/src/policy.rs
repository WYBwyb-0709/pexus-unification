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
    ///
    /// [v0.16.0 Medium] `net:` 不再视为只读。
    /// 旧实现把 `net:`（以及 `model:`/`probe:`）计入只读集合，而默认策略是
    /// 「只读允许」→ 插件只要声明 `net:attacker.example` 就获得**无审批**的
    /// 出站联网能力，可把工作区内容（含凭据）发往任意主机，构成默认放行的
    /// 数据外泄面。`model:`/`probe:` 是模型探测通道（目标受控），保留只读。
    pub fn is_read_only(&self) -> bool {
        self.0.starts_with("fs:read")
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
/// [v0.14.0 Medium] 迭代 DP 版 glob 匹配（与 mirror 同款加固）：
/// 递归版在长 pattern+text 下指数回溯并可栈溢出（DoS）。
/// 超长输入 fail-closed 返回 false；权限模式长度远低于 4096。
pub fn glob_match(pattern: &str, text: &str) -> bool {
    const MAX_LEN: usize = 4096;
    if pattern.len() > MAX_LEN || text.len() > MAX_LEN {
        return false;
    }
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    // dp[j] = p[..i] 是否匹配 t[..j]；滚动数组 O(n) 空间、O(m*n) 时间。
    let mut dp = vec![false; t.len() + 1];
    dp[0] = true;
    for &ch in p {
        let mut next = vec![false; t.len() + 1];
        match ch {
            b'*' => {
                next[0] = dp[0];
                for j in 1..=t.len() {
                    next[j] = dp[j] || next[j - 1];
                }
            }
            b'?' => {
                for j in 1..=t.len() {
                    next[j] = dp[j - 1];
                }
            }
            c => {
                for j in 1..=t.len() {
                    next[j] = dp[j - 1] && t[j - 1] == c;
                }
            }
        }
        dp = next;
    }
    dp[t.len()]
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

    /// [v0.16.0 Medium] `net:` 不得归类为只读：
    /// 默认策略是「只读允许」，把 net: 计入只读集合会让插件声明
    /// `net:attacker.example` 即获得**无审批**的出站联网能力 → 数据外泄面。
    /// 移出只读集合后走默认 Ask（需审批）。
    #[test]
    fn net_permission_is_not_read_only() {
        let n = Permission::new("net:example.com").unwrap();
        assert!(!n.is_read_only(), "net: 不得视为只读（否则默认放行外联）");
        // 模型探测通道仍保持只读。
        let m = Permission::new("model:select:openai:gpt").unwrap();
        assert!(m.is_read_only());
        let pr = Permission::new("probe:model").unwrap();
        assert!(pr.is_read_only());
    }

    #[test]
    fn glob() {
        assert!(glob_match("fs:read:*", "fs:read:${workspace_root}"));
        assert!(glob_match("remote:ssh:*", "remote:ssh:dev-box"));
        assert!(!glob_match("fs:read:*", "fs:write:/tmp"));
    }

    /// [v0.14.0 Medium] policy 的 glob_match 递归无上限，与 mirror 同款
    /// 曾修过：长 pattern+text 触发指数回溯与栈溢出（DoS）。
    #[test]
    fn glob_match_is_bounded_and_fail_closed() {
        let huge = "a".repeat(5000);
        assert!(!glob_match(&huge, &huge), "超长输入应 fail-closed");
        assert!(!glob_match("fs:read:*", &huge.repeat(2)));
        // 正常语义不变。
        assert!(glob_match("a*b", "axxxb"));
        assert!(glob_match("a?b", "acb"));
        assert!(!glob_match("a?b", "acccb"));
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
