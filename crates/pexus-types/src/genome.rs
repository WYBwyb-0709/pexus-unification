//! 插件基因组（§2.2 / §5）。基因组是权威格式（YAML）；defineGenome 只是构建器。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{Mode, Permission};

/// 来源维度：原生 / 移植 / 生成。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Native,
    Ported,
    Forged,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Native => "native",
            Origin::Ported => "ported",
            Origin::Forged => "forged",
        }
    }
}

/// 签名状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Signature {
    Signed,
    Unsigned,
}

/// 风险维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Normal,
    Opaque,
    High,
}

impl Risk {
    pub fn rank(self) -> u8 {
        match self {
            Risk::Normal => 0,
            Risk::Opaque => 1,
            Risk::High => 2,
        }
    }
}

/// 生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum GenomeStatus {
    #[default]
    Draft,
    Reviewed,
    Signed,
    Installed,
    Active,
    Deprecated,
    Archived,
}

impl GenomeStatus {
    pub fn can_load(self) -> bool {
        matches!(
            self,
            GenomeStatus::Signed
                | GenomeStatus::Installed
                | GenomeStatus::Active
                | GenomeStatus::Deprecated
        )
    }
}

/// 工具声明。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDecl {
    pub name: String,
    pub schema: String,
    #[serde(default)]
    pub reversible: bool,
    #[serde(default)]
    pub read_only: bool,
}

/// Skill 声明。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDecl {
    pub name: String,
    pub path: String,
}

/// 能力集合。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default)]
    pub tools: Vec<ToolDecl>,
    #[serde(default)]
    pub skills: Vec<SkillDecl>,
}

/// 测试声明。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Tests {
    #[serde(default)]
    pub functional: Vec<String>,
    #[serde(default)]
    pub permission_boundary: Vec<String>,
    #[serde(default)]
    pub smoke: Vec<String>,
    #[serde(default)]
    pub privilege_denial: Vec<String>,
}

/// 迁移声明。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Migration {
    pub from: String,
    pub script: String,
}

/// 血缘声明。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lineage {
    pub parent: Option<String>,
    pub forged_by: Option<String>,
    pub forged_at: Option<String>,
    pub generation: u32,
}

/// 依赖声明。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Dependencies {
    pub pexus: Option<String>,
    #[serde(default)]
    pub plugins: Vec<String>,
}

/// Plugin Genome 权威格式。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Genome {
    pub genome: u32,
    pub id: String,
    pub version: String,
    pub origin: Origin,
    pub signature: Signature,
    pub risk: Risk,
    #[serde(default)]
    pub allowed_modes: Vec<Mode>,
    #[serde(default)]
    pub capabilities: Capabilities,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub dependencies: Dependencies,
    #[serde(default)]
    pub tests: Tests,
    pub migration: Option<Migration>,
    pub lineage: Option<Lineage>,
    /// 代码/资源哈希（签名覆盖）。
    pub code_hash: Option<String>,
    /// 签名值（由本地密钥/官方密钥生成）。
    pub signature_value: Option<String>,
    /// 当前状态（运行时字段，可不在 YAML 中出现）。
    #[serde(default)]
    pub status: GenomeStatus,
}

impl Genome {
    /// 解析 YAML 文本。
    pub fn from_yaml(yaml: &str) -> crate::Result<Self> {
        serde_yaml::from_str(yaml).map_err(|e| crate::PexusError::Serialization(e.to_string()))
    }

    pub fn to_yaml(&self) -> crate::Result<String> {
        serde_yaml::to_string(self).map_err(|e| crate::PexusError::Serialization(e.to_string()))
    }

    /// 静态校验：结构完整性 + 版本 + 权限格式 + 模式合法性。
    pub fn validate(&self) -> crate::Result<()> {
        if self.genome != 1 {
            return Err(crate::PexusError::Config(format!(
                "不支持的 genome 版本: {}",
                self.genome
            )));
        }
        if self.id.trim().is_empty() || self.version.trim().is_empty() {
            return Err(crate::PexusError::Config("id/version 不能为空".into()));
        }
        if self.allowed_modes.is_empty() {
            return Err(crate::PexusError::Config("allowed_modes 不能为空".into()));
        }
        for p in &self.permissions {
            Permission::parse(p)?;
        }
        for t in &self.capabilities.tools {
            if t.name.trim().is_empty() || t.schema.trim().is_empty() {
                return Err(crate::PexusError::Config("工具声明缺字段".into()));
            }
        }
        Ok(())
    }

    /// 权限子集判断：self 的权限是否被 other 覆盖（用于插件依赖与反身扩展）。
    pub fn permissions_subset_of(&self, other: &Self) -> bool {
        self.permissions
            .iter()
            .all(|p| other.permissions.contains(p))
    }

    /// 加载规则（§5 表格）。返回是否允许加载及原因。
    pub fn load_decision(&self, mode: Mode) -> LoadDecision {
        use Origin::*;
        use Risk::*;
        use Signature::*;

        if self.risk == High {
            return LoadDecision::Deny("高风险插件默认拒绝".into());
        }
        if self.risk == Opaque {
            return LoadDecision::RequireApproval("opaque 插件需整体审批".into());
        }
        match (self.origin, self.signature) {
            (Native, Signed) => LoadDecision::Allow,
            (Native, Unsigned) => {
                if mode == Mode::Creative {
                    LoadDecision::Allow
                } else {
                    LoadDecision::RequireApproval("未签名原生插件需显式白名单".into())
                }
            }
            (Ported, Signed) => LoadDecision::Allow,
            (Ported, Unsigned) => LoadDecision::RequireApproval("移植插件需审批".into()),
            (Forged, _) => {
                if mode == Mode::Creative {
                    LoadDecision::RequireApproval("生成插件需隔离加载 + 审批".into())
                } else {
                    LoadDecision::Deny("生成插件只能在创造模式加载".into())
                }
            }
        }
    }

    /// 代码哈希（简化：对规范化 YAML 做 sha256，不含签名字段）。
    pub fn compute_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut clone = self.clone();
        clone.code_hash = None;
        clone.signature_value = None;
        let body = serde_yaml::to_string(&clone).unwrap_or_default();
        hex::encode(Sha256::digest(body.as_bytes()))
    }
}

/// 加载决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadDecision {
    Allow,
    RequireApproval(String),
    Deny(String),
}

impl LoadDecision {
    pub fn allowed(&self) -> bool {
        matches!(self, LoadDecision::Allow)
    }
}

/// 注册表 epoch：全局持久能力集的版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Epoch(pub u64);

impl Epoch {
    pub fn bump(self) -> Self {
        Epoch(self.0 + 1)
    }
}

/// 注册事务中的操作。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RegistryOp {
    Mount { genome: Genome },
    Unmount { id: String },
    EnableTool { plugin: String, tool: String },
    DisableTool { plugin: String, tool: String },
}

/// 注册事务结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryCommit {
    pub tx_id: String,
    pub epoch_before: Epoch,
    pub epoch_after: Epoch,
    pub ops: Vec<RegistryOp>,
    pub rolled_back: bool,
}

/// 插件实例句柄信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginHandle {
    pub id: String,
    pub version: String,
    pub epoch: Epoch,
    pub disposers: Vec<String>,
    pub mounted_at_ms: i64,
}

/// 血缘比较：计算两个基因组的差异摘要（供 UI 展示）。
pub fn diff_summary(old: &Genome, new: &Genome) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if old.version != new.version {
        out.insert(
            "version".into(),
            format!("{} → {}", old.version, new.version),
        );
    }
    if old.permissions != new.permissions {
        out.insert(
            "permissions".into(),
            format!("{:?} → {:?}", old.permissions, new.permissions),
        );
    }
    if old.risk != new.risk {
        out.insert("risk".into(), format!("{:?} → {:?}", old.risk, new.risk));
    }
    if old.origin != new.origin {
        out.insert(
            "origin".into(),
            format!("{:?} → {:?}", old.origin, new.origin),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Genome {
        Genome {
            genome: 1,
            id: "pexus.tool.git_summary".into(),
            version: "0.3.1".into(),
            origin: Origin::Native,
            signature: Signature::Signed,
            risk: Risk::Normal,
            allowed_modes: vec![Mode::Standard, Mode::Creative],
            capabilities: Capabilities::default(),
            permissions: vec!["shell:git".into()],
            dependencies: Dependencies::default(),
            tests: Tests::default(),
            migration: None,
            lineage: None,
            code_hash: None,
            signature_value: None,
            status: GenomeStatus::Draft,
        }
    }

    #[test]
    fn yaml_roundtrip_and_validate() {
        let g = sample();
        let yaml = g.to_yaml().unwrap();
        let back = Genome::from_yaml(&yaml).unwrap();
        assert_eq!(back.id, g.id);
        back.validate().unwrap();
    }

    #[test]
    fn load_rules() {
        let mut g = sample();
        assert_eq!(g.load_decision(Mode::Standard), LoadDecision::Allow);
        g.signature = Signature::Unsigned;
        assert!(matches!(
            g.load_decision(Mode::Standard),
            LoadDecision::RequireApproval(_)
        ));
        g.origin = Origin::Forged;
        assert!(matches!(
            g.load_decision(Mode::Standard),
            LoadDecision::Deny(_)
        ));
        assert!(matches!(
            g.load_decision(Mode::Creative),
            LoadDecision::RequireApproval(_)
        ));
        g.risk = Risk::High;
        assert!(matches!(
            g.load_decision(Mode::Creative),
            LoadDecision::Deny(_)
        ));
    }

    #[test]
    fn hash_stable() {
        assert_eq!(sample().compute_hash(), sample().compute_hash());
    }
}
