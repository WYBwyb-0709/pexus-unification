//! 目录配置与 Guide 模型（§2.6 / §14）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::{Mode, PexusError, Result};

/// 目录符号。工具调用必须使用符号路径或绝对路径；Core 展开符号路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirSymbol {
    WorkspaceRoot,
    PluginRoot,
    LedgerRoot,
    CacheRoot,
    ShadowRoot,
    LogRoot,
    ModelConfigRoot,
    CoreInstall,
    SignatureRoot,
    GuideSignature,
}

impl DirSymbol {
    pub fn as_str(self) -> &'static str {
        match self {
            DirSymbol::WorkspaceRoot => "${workspace_root}",
            DirSymbol::PluginRoot => "${plugin_root}",
            DirSymbol::LedgerRoot => "${ledger_root}",
            DirSymbol::CacheRoot => "${cache_root}",
            DirSymbol::ShadowRoot => "${shadow_root}",
            DirSymbol::LogRoot => "${log_root}",
            DirSymbol::ModelConfigRoot => "${model_config_root}",
            DirSymbol::CoreInstall => "${core_install}",
            DirSymbol::SignatureRoot => "${signature_root}",
            DirSymbol::GuideSignature => "${guide_signature}",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "${workspace_root}" => Some(DirSymbol::WorkspaceRoot),
            "${plugin_root}" => Some(DirSymbol::PluginRoot),
            "${ledger_root}" => Some(DirSymbol::LedgerRoot),
            "${cache_root}" => Some(DirSymbol::CacheRoot),
            "${shadow_root}" => Some(DirSymbol::ShadowRoot),
            "${log_root}" => Some(DirSymbol::LogRoot),
            "${model_config_root}" => Some(DirSymbol::ModelConfigRoot),
            "${core_install}" => Some(DirSymbol::CoreInstall),
            "${signature_root}" => Some(DirSymbol::SignatureRoot),
            "${guide_signature}" => Some(DirSymbol::GuideSignature),
            _ => None,
        }
    }

    pub fn user_configurable(self) -> bool {
        !matches!(
            self,
            DirSymbol::CoreInstall | DirSymbol::SignatureRoot | DirSymbol::GuideSignature
        )
    }
}

/// 目录映射。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryMap {
    pub values: BTreeMap<String, PathBuf>,
    /// 固定目录不可由用户修改。
    #[serde(default)]
    pub frozen: Vec<String>,
}

impl DirectoryMap {
    pub fn defaults(base: &Path) -> Self {
        let mut values = BTreeMap::new();
        values.insert("workspace_root".into(), base.join("workspace"));
        values.insert("plugin_root".into(), base.join("plugins"));
        values.insert("ledger_root".into(), base.join("ledger"));
        values.insert("cache_root".into(), base.join("cache"));
        values.insert("shadow_root".into(), base.join("shadow"));
        values.insert("log_root".into(), base.join("logs"));
        values.insert("model_config_root".into(), base.join("config/models"));
        values.insert("core_install".into(), base.join("core"));
        values.insert("signature_root".into(), base.join("signatures"));
        values.insert("guide_signature".into(), base.join("signatures/guide"));
        Self {
            values,
            frozen: vec![
                "core_install".into(),
                "signature_root".into(),
                "guide_signature".into(),
            ],
        }
    }

    pub fn get(&self, symbol: DirSymbol) -> Result<&Path> {
        self.values
            .get(
                symbol
                    .as_str()
                    .trim_start_matches("${")
                    .trim_end_matches('}'),
            )
            .map(|p| p.as_path())
            .ok_or_else(|| PexusError::Config(format!("目录未配置: {}", symbol.as_str())))
    }

    /// 展开路径中的符号。未知符号直接拒绝。
    pub fn expand(&self, path: &str) -> Result<PathBuf> {
        let mut result = path.to_string();
        for (key, value) in &self.values {
            let token = format!("${{{key}}}");
            if result.contains(&token) {
                result = result.replace(&token, &value.to_string_lossy());
            }
        }
        if result.contains("${") {
            return Err(PexusError::Config(format!("未知目录符号: {path}")));
        }
        Ok(PathBuf::from(result))
    }

    pub fn set(&mut self, symbol: DirSymbol, path: PathBuf) -> Result<()> {
        let key = symbol
            .as_str()
            .trim_start_matches("${")
            .trim_end_matches('}')
            .to_string();
        if self.frozen.contains(&key) {
            return Err(PexusError::Config(format!("固定目录不可修改: {key}")));
        }
        if !symbol.user_configurable() {
            return Err(PexusError::Config(format!("目录不可配置: {key}")));
        }
        if path.exists() && !path.is_dir() {
            return Err(PexusError::Config(format!(
                "路径不是目录: {}",
                path.display()
            )));
        }
        self.values.insert(key, path);
        Ok(())
    }
}

/// Guide 摘要条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuideSection {
    pub title: String,
    pub content: String,
}

/// Guide 文档。每个 agent（含 subagent）必须加载。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Guide {
    pub version: String,
    pub signature: Option<String>,
    pub instance_id: String,
    pub directories: DirectoryMap,
    pub sections: Vec<GuideSection>,
    /// 用户追加片段（不可覆盖 Core 片段）。
    pub user_fragments: Vec<GuideSection>,
    pub superseded: bool,
}

impl Guide {
    pub fn new(instance_id: impl Into<String>, directories: DirectoryMap) -> Self {
        Self {
            version: "1".into(),
            signature: None,
            instance_id: instance_id.into(),
            directories,
            sections: Vec::new(),
            user_fragments: Vec::new(),
            superseded: false,
        }
    }

    /// 渲染为 agent 可读的摘要文本。
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Pexus Unification Guide v{}\n\n", self.version));
        out.push_str(&format!("实例: {}\n\n", self.instance_id));
        out.push_str("## 目录映射\n");
        for (k, v) in &self.directories.values {
            out.push_str(&format!("- ${{{k}}} = {}\n", v.display()));
        }
        out.push('\n');
        for s in &self.sections {
            out.push_str(&format!("## {}\n{}\n\n", s.title, s.content));
        }
        if !self.user_fragments.is_empty() {
            out.push_str("## 用户片段\n");
            for s in &self.user_fragments {
                out.push_str(&format!("### {}\n{}\n\n", s.title, s.content));
            }
        }
        out
    }

    pub fn append_user_fragment(&mut self, title: impl Into<String>, content: impl Into<String>) {
        self.user_fragments.push(GuideSection {
            title: title.into(),
            content: content.into(),
        });
    }

    /// 指南与目录配置一致性校验：Guide 中的目录必须与当前映射一致。
    pub fn consistent_with(&self, current: &DirectoryMap) -> bool {
        self.directories.values == current.values
    }
}

/// 运行时配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub instance_id: String,
    pub base_dir: PathBuf,
    pub default_mode: Mode,
    pub directories: DirectoryMap,
    /// 急停是否启用 loopback HTTP。
    pub halt_http: bool,
    pub halt_http_port: u16,
    /// 兼容宿主空闲卸载时间（秒）。
    pub compat_idle_unload_secs: u64,
    pub subagent_max_depth: u32,
    pub subagent_max_concurrent: usize,
    pub guide_required: bool,
}

impl RuntimeConfig {
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        let base_dir = base_dir.into();
        let directories = DirectoryMap::defaults(&base_dir);
        Self {
            instance_id: crate::new_id(),
            base_dir,
            default_mode: Mode::Standard,
            directories,
            halt_http: true,
            halt_http_port: 8787,
            compat_idle_unload_secs: 60,
            subagent_max_depth: 2,
            subagent_max_concurrent: 4,
            guide_required: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_mapping() {
        for s in [
            DirSymbol::WorkspaceRoot,
            DirSymbol::PluginRoot,
            DirSymbol::LedgerRoot,
            DirSymbol::CacheRoot,
            DirSymbol::ShadowRoot,
            DirSymbol::LogRoot,
            DirSymbol::ModelConfigRoot,
        ] {
            assert_eq!(DirSymbol::parse(s.as_str()), Some(s));
        }
    }

    #[test]
    fn expand_and_freeze() {
        let mut d = DirectoryMap::defaults(Path::new("/px"));
        assert_eq!(
            d.expand("${workspace_root}/a").unwrap(),
            PathBuf::from("/px/workspace/a")
        );
        assert!(d.expand("${unknown}/a").is_err());
        assert!(d
            .set(DirSymbol::CoreInstall, PathBuf::from("/tmp"))
            .is_err());
        assert!(d
            .set(DirSymbol::WorkspaceRoot, PathBuf::from("/tmp/w"))
            .is_ok());
    }

    #[test]
    fn guide_consistency_and_fragment() {
        let d = DirectoryMap::defaults(Path::new("/px"));
        let mut g = Guide::new("inst", d.clone());
        assert!(g.consistent_with(&d));
        g.append_user_fragment("note", "hello");
        assert!(g.render().contains("hello"));
        let mut d2 = d.clone();
        d2.values
            .insert("cache_root".into(), PathBuf::from("/other"));
        assert!(!g.consistent_with(&d2));
    }
}
