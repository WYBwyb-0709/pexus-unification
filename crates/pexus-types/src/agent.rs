//! Subagent 与 Ask 契约（§2.7 / §2.8）。

use serde::{Deserialize, Serialize};

use crate::{Permission, PexusError, Result};

/// 隔离级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    Session,
    Process,
    Container,
}

impl Isolation {
    pub fn rank(self) -> u8 {
        match self {
            Isolation::Session => 0,
            Isolation::Process => 1,
            Isolation::Container => 2,
        }
    }
}

/// 预算。任一维度超限即中止。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Budget {
    pub tokens: Option<u64>,
    pub wall_clock_ms: Option<u64>,
    pub tool_calls: Option<u64>,
    pub cost_usd: Option<f64>,
}

impl Budget {
    pub fn exceeded(&self, used: &Usage) -> Option<String> {
        if let Some(max) = self.tokens {
            if used.tokens > max {
                return Some(format!("tokens {} > {}", used.tokens, max));
            }
        }
        if let Some(max) = self.wall_clock_ms {
            if used.wall_clock_ms > max {
                return Some(format!("wall_clock_ms {} > {}", used.wall_clock_ms, max));
            }
        }
        if let Some(max) = self.tool_calls {
            if used.tool_calls > max {
                return Some(format!("tool_calls {} > {}", used.tool_calls, max));
            }
        }
        if let Some(max) = self.cost_usd {
            if used.cost_usd > max {
                return Some(format!("cost_usd {} > {}", used.cost_usd, max));
            }
        }
        None
    }
}

/// 用量计数。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub tokens: u64,
    pub wall_clock_ms: u64,
    pub tool_calls: u64,
    pub cost_usd: f64,
}

/// Subagent 派生规格。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentSpec {
    pub task: String,
    pub model: Option<String>,
    pub tools: Option<Vec<String>>,
    pub permissions: Vec<Permission>,
    pub budget: Budget,
    pub deadline_ms: Option<u64>,
    pub isolation: Isolation,
    pub parent_correlation_id: Option<String>,
    pub depth: u32,
}

impl SubagentSpec {
    pub fn new(task: impl Into<String>) -> Self {
        Self {
            task: task.into(),
            model: None,
            tools: None,
            permissions: Vec::new(),
            budget: Budget::default(),
            deadline_ms: None,
            isolation: Isolation::Process,
            parent_correlation_id: None,
            depth: 0,
        }
    }

    /// 校验权限子集不可提权：每个子权限必须出现在父集合中。
    pub fn validate_subset(&self, parent: &[Permission]) -> Result<()> {
        for p in &self.permissions {
            if !parent.contains(p) {
                return Err(PexusError::Permission(format!(
                    "subagent 权限提权被拒绝: {p}"
                )));
            }
        }
        Ok(())
    }
}

/// Subagent 状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentState {
    Spawning,
    Running,
    Completed,
    Cancelled,
    Failed,
}

/// Subagent 句柄信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentHandle {
    pub id: String,
    pub session: String,
    pub state: SubagentState,
    pub depth: u32,
    pub isolation: Isolation,
    pub model: Option<String>,
    pub tools: Vec<String>,
    pub usage: Usage,
    pub created_at_ms: i64,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
}

/// Ask 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    Clarify,
    Choose,
    Confirm,
    Input,
    Approve,
}

impl AskKind {
    pub fn is_high_risk_kind(self) -> bool {
        matches!(self, AskKind::Approve | AskKind::Confirm)
    }
}

/// Ask 请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskRequest {
    pub id: String,
    pub question: String,
    pub kind: AskKind,
    pub options: Vec<String>,
    pub timeout_ms: Option<u64>,
    pub default: Option<String>,
    pub blocking: bool,
    pub session: String,
    pub correlation_id: String,
    pub risk_note: Option<String>,
}

impl AskRequest {
    pub fn new(
        question: impl Into<String>,
        kind: AskKind,
        session: impl Into<String>,
        correlation_id: impl Into<String>,
    ) -> Self {
        Self {
            id: crate::new_id(),
            question: question.into(),
            kind,
            options: Vec::new(),
            timeout_ms: None,
            default: None,
            blocking: true,
            session: session.into(),
            correlation_id: correlation_id.into(),
            risk_note: None,
        }
    }
}

/// Ask 响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskResponse {
    pub id: String,
    pub answer: String,
    pub accepted: bool,
    pub timed_out: bool,
    pub at_ms: i64,
}

/// Ask 队列条目（按会话隔离，按优先级排序）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedAsk {
    pub request: AskRequest,
    pub priority: u8,
    pub enqueued_at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_exceeded() {
        let b = Budget {
            tokens: Some(100),
            tool_calls: Some(2),
            ..Default::default()
        };
        assert!(b
            .exceeded(&Usage {
                tokens: 101,
                ..Default::default()
            })
            .is_some());
        assert!(b
            .exceeded(&Usage {
                tool_calls: 3,
                ..Default::default()
            })
            .is_some());
        assert!(b
            .exceeded(&Usage {
                tokens: 50,
                tool_calls: 1,
                ..Default::default()
            })
            .is_none());
    }

    #[test]
    fn subset_validation() {
        let parent = vec![
            Permission::new("fs:read:/w").unwrap(),
            Permission::new("shell:git").unwrap(),
        ];
        let mut spec = SubagentSpec::new("x");
        spec.permissions.push(parent[0].clone());
        assert!(spec.validate_subset(&parent).is_ok());
        spec.permissions
            .push(Permission::new("net:evil.com").unwrap());
        assert!(spec.validate_subset(&parent).is_err());
    }

    #[test]
    fn isolation_rank() {
        assert!(Isolation::Container.rank() > Isolation::Process.rank());
        assert!(Isolation::Process.rank() > Isolation::Session.rank());
    }
}
