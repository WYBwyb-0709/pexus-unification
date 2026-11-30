//! 工具契约与 Tool Catalog（§2.1 / §4.2 / §11）。

use serde::{Deserialize, Serialize};

use crate::{Mode, Permission, PexusError, Result};

/// 工具副作用分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SideEffect {
    None,
    Read,
    Write,
    External,
    Irreversible,
}

impl SideEffect {
    /// 严重度序号：用于取「更严格」的副作用声明。
    fn rank(self) -> u8 {
        match self {
            SideEffect::None => 0,
            SideEffect::Read => 1,
            SideEffect::Write => 2,
            SideEffect::External => 3,
            SideEffect::Irreversible => 4,
        }
    }

    /// [v0.6.0 High] 取两个声明中更严格者。
    ///
    /// 自声明（genome 的 `read_only`）不可作为安全决策依据：恶意插件可声明
    /// `read_only:true` 把副作用降级为 Read，从而跳过审批与高风险账本强制点。
    /// Host 侧以「catalog 真实副作用」与「registry 声明」取严格者，杜绝降级。
    pub fn stricter(self, other: SideEffect) -> SideEffect {
        if self.rank() >= other.rank() {
            self
        } else {
            other
        }
    }

    /// 是否为有副作用（写/外部/不可逆）。
    pub fn is_mutating(self) -> bool {
        self.rank() >= SideEffect::Write.rank()
    }
}

/// 可逆性分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reversibility {
    Full,
    Partial,
    None,
}

/// JSON Schema 简化表示（生产环境可替换为完整 JSON Schema）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_object")]
    pub parameters: serde_json::Value,
    #[serde(default)]
    pub required: Vec<String>,
    /// 何时应当使用该工具 / 何时不应使用（MCP 最佳实践：帮 Agent 正确选择工具）。
    #[serde(default)]
    pub when_to_use: Option<String>,
    /// 调用示例，帮助 Agent 构造正确实参。
    #[serde(default)]
    pub examples: Vec<String>,
    /// 副作用提示（读/写/外部/不可逆），供 Agent 判断是否需要审批。
    #[serde(default)]
    pub side_effect_hint: Option<String>,
    /// schema 文件路径（相对插件根，由 Core 展开）。
    #[serde(default)]
    pub source: Option<String>,
}

fn default_object() -> serde_json::Value {
    serde_json::json!({"type": "object", "properties": {}})
}

/// 工具描述符：Catalog 中可被搜索/描述/展开的单元。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDescriptor {
    pub name: String,
    pub plugin: String,
    pub schema: ToolSchema,
    pub permissions: Vec<Permission>,
    pub side_effect: SideEffect,
    pub reversibility: Reversibility,
    #[serde(default)]
    pub tags: Vec<String>,
    pub enabled: bool,
    pub core: bool,
}

impl ToolDescriptor {
    pub fn is_read_only(&self) -> bool {
        matches!(self.side_effect, SideEffect::None | SideEffect::Read)
    }
}

/// 工具调用请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
    pub arguments: serde_json::Value,
    pub session: String,
    pub mode: Mode,
    pub correlation_id: Option<String>,
}

/// 工具调用结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub ok: bool,
    pub content: serde_json::Value,
    pub reversible: bool,
    pub side_effect: SideEffect,
    /// 若不可重放，回放时只展示记录。
    pub replayable: bool,
    pub duration_ms: u64,
    pub error: Option<String>,
}

impl ToolResult {
    pub fn success(content: serde_json::Value) -> Self {
        Self {
            ok: true,
            content,
            reversible: true,
            side_effect: SideEffect::Read,
            replayable: true,
            duration_ms: 0,
            error: None,
        }
    }

    pub fn failure(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            content: serde_json::Value::Null,
            reversible: true,
            side_effect: SideEffect::None,
            replayable: true,
            duration_ms: 0,
            error: Some(msg.into()),
        }
    }
}

/// Tool Catalog 搜索请求（PTC 元工具）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogSearch {
    pub query: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// 是否包含只读工具之外的写入工具。
    #[serde(default)]
    pub include_write: bool,
}

fn default_limit() -> usize {
    20
}

/// 搜索命中。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogHit {
    pub name: String,
    pub score: f64,
    pub description: String,
    pub tags: Vec<String>,
    pub side_effect: SideEffect,
    pub reversibility: Reversibility,
    pub permissions: Vec<String>,
}

/// 搜索相关性评分：名称/标签/描述加权匹配。
pub fn relevance(desc: &ToolDescriptor, query: &str) -> f64 {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return 0.0;
    }
    let name = desc.name.to_ascii_lowercase();
    let description = desc.schema.description.to_ascii_lowercase();
    let tags: Vec<String> = desc.tags.iter().map(|t| t.to_ascii_lowercase()).collect();
    let mut score = 0.0;
    if name.contains(&q) {
        score += 10.0;
    }
    if name.split(|c: char| !c.is_alphanumeric()).any(|w| w == q) {
        score += 6.0;
    }
    for t in &tags {
        if t.contains(&q) {
            score += 4.0;
        }
    }
    if description.contains(&q) {
        score += 2.0;
    }
    // 词级匹配
    for word in q.split_whitespace() {
        if name.contains(word) {
            score += 1.5;
        }
        if description.contains(word) {
            score += 0.5;
        }
    }
    score
}

/// 校验工具调用参数（必填字段 + 类型粗校验）。
pub fn validate_arguments(schema: &ToolSchema, args: &serde_json::Value) -> Result<()> {
    let obj = args
        .as_object()
        .ok_or_else(|| PexusError::Contract("工具参数必须是对象".into()))?;
    for required in &schema.required {
        if !obj.contains_key(required) {
            return Err(PexusError::Contract(format!("缺少必填参数: {required}")));
        }
    }
    if let Some(props) = schema
        .parameters
        .get("properties")
        .and_then(|p| p.as_object())
    {
        for (k, v) in obj {
            if let Some(spec) = props.get(k) {
                let expected = spec.get("type").and_then(|t| t.as_str());
                let actual = match v {
                    serde_json::Value::String(_) => "string",
                    serde_json::Value::Number(_) => "number",
                    serde_json::Value::Bool(_) => "boolean",
                    serde_json::Value::Array(_) => "array",
                    serde_json::Value::Object(_) => "object",
                    serde_json::Value::Null => "null",
                };
                if let Some(exp) = expected {
                    if exp != actual {
                        return Err(PexusError::Contract(format!(
                            "参数 {k} 类型不匹配: 期望 {exp}, 实际 {actual}"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc() -> ToolDescriptor {
        ToolDescriptor {
            name: "git_summary".into(),
            plugin: "pexus.tool.git".into(),
            schema: ToolSchema {
                name: "git_summary".into(),
                description: "Summarize git commits".into(),
                parameters: serde_json::json!({"type":"object","properties":{"count":{"type":"number"}}}),
                required: vec!["count".into()],
                when_to_use: None,
                examples: vec![],
                side_effect_hint: None,
                source: None,
            },
            permissions: vec![Permission::new("shell:git").unwrap()],
            side_effect: SideEffect::Read,
            reversibility: Reversibility::Full,
            tags: vec!["git".into(), "vcs".into()],
            enabled: true,
            core: false,
        }
    }

    #[test]
    fn relevance_scoring() {
        assert!(relevance(&desc(), "git") > 0.0);
        assert_eq!(relevance(&desc(), ""), 0.0);
        assert!(relevance(&desc(), "git") > relevance(&desc(), "unrelated"));
    }

    #[test]
    fn argument_validation() {
        let d = desc();
        assert!(validate_arguments(&d.schema, &serde_json::json!({"count": 5})).is_ok());
        assert!(validate_arguments(&d.schema, &serde_json::json!({})).is_err());
        assert!(validate_arguments(&d.schema, &serde_json::json!({"count": "5"})).is_err());
    }
}
