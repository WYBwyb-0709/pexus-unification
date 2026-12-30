//! # pexus-types
//!
//! Pexus Unification R1 的共享语义类型。所有 crate 只依赖本 crate 定义的契约，
//! 不互相定义彼此的数据结构。本 crate 不做 IO，不承载业务逻辑。

pub mod agent;
pub mod config;
pub mod events;
pub mod external;
pub mod genome;
pub mod policy;
pub mod tool;

// 常用类型在 crate 根重导出，方便跨模块引用。
pub use policy::{Decision, Permission, PolicyRule};
// [v0.10.0] 工具结果可信边界：清洗 + 不可信围栏，供 bridge 在 text 表示上使用。
pub use tool::{fence_untrusted, sanitize_tool_json, sanitize_tool_text, SanitizedText};
pub use tool::{ToolCall, ToolDescriptor, ToolResult, ToolSchema};

use serde::{Deserialize, Serialize};

/// 运行模式。地平线与能力可见性由模式决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// 当下：暴露会话能力快照内的全部工具。
    Standard,
    /// 按需展开：初始只暴露核心工具与元工具。
    Ptc,
    /// 未来：可生成基因组并推移持久能力集。
    Creative,
    /// 冻结：固定种子/快照/版本，不产生持久副作用。
    Benchmark,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Standard => "standard",
            Mode::Ptc => "ptc",
            Mode::Creative => "creative",
            Mode::Benchmark => "benchmark",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "standard" => Some(Mode::Standard),
            "ptc" => Some(Mode::Ptc),
            "creative" | "forge" => Some(Mode::Creative),
            "benchmark" | "bench" => Some(Mode::Benchmark),
            _ => None,
        }
    }

    /// 模式切换是否允许直接到达（创造/基准需显式确认，由上层 Policy 处理）。
    pub fn requires_confirmation_to_enter(self) -> bool {
        matches!(self, Mode::Creative | Mode::Benchmark)
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 能力地平线。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Horizon {
    /// 会话能力快照内，已装即可见。
    Present,
    /// 初始只暴露核心工具集，按需搜索/展开。
    OnDemand,
    /// 可生成新插件并推移持久能力集。
    Future,
    /// 固定快照，不推移。
    Frozen,
}

impl Horizon {
    pub fn for_mode(mode: Mode) -> Self {
        match mode {
            Mode::Standard => Horizon::Present,
            Mode::Ptc => Horizon::OnDemand,
            Mode::Creative => Horizon::Future,
            Mode::Benchmark => Horizon::Frozen,
        }
    }
}

/// 会话标识。
pub type SessionId = String;
/// 插件标识。
pub type PluginId = String;
/// 工具名。
pub type ToolName = String;

/// 统一错误类型。各 crate 的错误可转换为本类型以便跨边界传播。
#[derive(Debug, thiserror::Error)]
pub enum PexusError {
    #[error("配置错误: {0}")]
    Config(String),
    #[error("契约违规: {0}")]
    Contract(String),
    #[error("权限拒绝: {0}")]
    Permission(String),
    #[error("策略拒绝: {0}")]
    Policy(String),
    #[error("未找到: {0}")]
    NotFound(String),
    #[error("资源冲突: {0}")]
    Conflict(String),
    #[error("超时: {0}")]
    Timeout(String),
    #[error("I/O 错误: {0}")]
    Io(String),
    #[error("序列化错误: {0}")]
    Serialization(String),
    #[error("外部宿主错误: {0}")]
    External(String),
    #[error("预算超限: {0}")]
    Budget(String),
    #[error("因果链错误: {0}")]
    Causation(String),
    #[error("急停: {0}")]
    Halted(String),
    #[error("内部错误: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, PexusError>;

/// 运行时全局唯一标识生成。
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 当前 RFC3339 UTC 时间戳（毫秒）。
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_roundtrip() {
        for m in [Mode::Standard, Mode::Ptc, Mode::Creative, Mode::Benchmark] {
            assert_eq!(Mode::parse(m.as_str()), Some(m));
        }
        assert_eq!(Mode::parse("forge"), Some(Mode::Creative));
        assert_eq!(Mode::parse("nope"), None);
    }

    #[test]
    fn horizon_mapping() {
        assert_eq!(Horizon::for_mode(Mode::Standard), Horizon::Present);
        assert_eq!(Horizon::for_mode(Mode::Ptc), Horizon::OnDemand);
        assert_eq!(Horizon::for_mode(Mode::Creative), Horizon::Future);
        assert_eq!(Horizon::for_mode(Mode::Benchmark), Horizon::Frozen);
    }
}
