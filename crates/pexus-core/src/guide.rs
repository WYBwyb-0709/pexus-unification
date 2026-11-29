//! Guide Provider：强制 Skill 加载与一致性检查（§2.6 / §14）。

use parking_lot::RwLock;
use std::collections::{BTreeMap, BTreeSet};

use pexus_types::config::{DirectoryMap, Guide, GuideSection};
use pexus_types::{new_id, PexusError, Result};

/// Guide 提供者状态。
#[derive(Default)]
pub struct GuideProvider {
    guide: RwLock<Option<Guide>>,
    /// 已加载 guide 的 (session, agent) 对。
    loaded: RwLock<BTreeSet<(String, String)>>,
    /// guide 版本 -> 目录映射指纹（用于一致性校验）。
    directory_fingerprints: RwLock<BTreeMap<String, String>>,
}

impl GuideProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// 安装/替换 Guide（由 Core 启动时调用）。目录不一致则拒绝加载。
    pub fn install(&self, guide: Guide, current_dirs: &DirectoryMap) -> Result<()> {
        if !guide.consistent_with(current_dirs) {
            return Err(PexusError::Config(
                "Guide 与目录配置不一致，拒绝加载".into(),
            ));
        }
        let fingerprint = fingerprint_dirs(current_dirs);
        let mut g = guide;
        g.version = if g.version.is_empty() {
            "1".into()
        } else {
            g.version
        };
        *self.guide.write() = Some(g.clone());
        self.directory_fingerprints
            .write()
            .insert(g.version.clone(), fingerprint);
        // 版本变化后清空已加载标记。
        self.loaded.write().clear();
        Ok(())
    }

    pub fn current(&self) -> Option<Guide> {
        self.guide.read().clone()
    }

    /// 检查是否已加载。返回 false 时 Contract Guard 必须自动加载并拒绝本次工具调用。
    pub fn is_loaded(&self, session: &str, agent: &str) -> bool {
        self.loaded
            .read()
            .contains(&(session.to_string(), agent.to_string()))
    }

    /// 加载 Guide（返回渲染文本）。Subagent 继承父版本并在下次调用前刷新。
    pub fn load(&self, session: &str, agent: &str) -> Result<String> {
        let g = self
            .guide
            .read()
            .clone()
            .ok_or_else(|| PexusError::NotFound("Guide 未安装".into()))?;
        if g.superseded {
            return Err(PexusError::Config("Guide 已被标记为 superseded".into()));
        }
        let expected = self
            .directory_fingerprints
            .read()
            .get(&g.version)
            .cloned()
            .unwrap_or_default();
        if expected != fingerprint_dirs(&g.directories) {
            return Err(PexusError::Config("Guide 目录指纹不一致".into()));
        }
        self.loaded
            .write()
            .insert((session.to_string(), agent.to_string()));
        Ok(g.render())
    }

    /// 刷新：卸载旧版本并重新加载（返回新文本）。
    pub fn refresh(&self, session: &str, agent: &str) -> Result<String> {
        self.loaded
            .write()
            .remove(&(session.to_string(), agent.to_string()));
        self.load(session, agent)
    }

    /// 追加用户片段（不可覆盖 Core 片段）。
    pub fn append_user_fragment(
        &self,
        title: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<()> {
        let mut guard = self.guide.write();
        let g = guard
            .as_mut()
            .ok_or_else(|| PexusError::NotFound("Guide 未安装".into()))?;
        g.append_user_fragment(title, content);
        self.loaded.write().clear();
        Ok(())
    }

    /// 目录变更后刷新 Guide，旧版标记 superseded。
    pub fn on_directories_changed(&self, current_dirs: &DirectoryMap) -> Result<()> {
        let old = self
            .guide
            .read()
            .clone()
            .ok_or_else(|| PexusError::NotFound("Guide 未安装".into()))?;
        let mut old = old;
        old.superseded = true;
        // 新 Guide 保留用户片段与章节。
        let mut new = Guide::new(new_id(), current_dirs.clone());
        new.version = format!("{}b", old.version);
        new.sections = old.sections.clone();
        new.user_fragments = old.user_fragments.clone();
        self.install(new, current_dirs)
    }

    /// 追加 Core 章节（仅 Core 自身可调用）。
    pub fn add_core_section(
        &self,
        title: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<()> {
        let mut guard = self.guide.write();
        let g = guard
            .as_mut()
            .ok_or_else(|| PexusError::NotFound("Guide 未安装".into()))?;
        g.sections.push(GuideSection {
            title: title.into(),
            content: content.into(),
        });
        self.loaded.write().clear();
        Ok(())
    }
}

fn fingerprint_dirs(dirs: &DirectoryMap) -> String {
    use sha2::{Digest, Sha256};
    let mut keys: Vec<_> = dirs.values.iter().collect();
    keys.sort_by(|a, b| a.0.cmp(b.0));
    let body = keys
        .iter()
        .map(|(k, v)| format!("{k}={}", v.display()))
        .collect::<Vec<_>>()
        .join("|");
    hex::encode(Sha256::digest(body.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn guide_requires_load_before_tools() {
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let p = GuideProvider::new();
        p.install(Guide::new("inst", dirs.clone()), &dirs).unwrap();
        assert!(!p.is_loaded("s1", "main"));
        assert!(p.load("s1", "main").is_ok());
        assert!(p.is_loaded("s1", "main"));
        assert!(!p.is_loaded("s2", "main"));
    }

    #[test]
    fn inconsistent_guide_rejected() {
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let mut other = dirs.clone();
        other
            .values
            .insert("cache_root".into(), Path::new("/other").into());
        let p = GuideProvider::new();
        assert!(p.install(Guide::new("inst", other), &dirs).is_err());
    }

    #[test]
    fn user_fragment_and_refresh() {
        let dirs = DirectoryMap::defaults(Path::new("/px"));
        let p = GuideProvider::new();
        p.install(Guide::new("inst", dirs.clone()), &dirs).unwrap();
        p.append_user_fragment("note", "hello").unwrap();
        assert!(p.load("s", "main").unwrap().contains("hello"));
        p.refresh("s", "main").unwrap();
        assert!(p.is_loaded("s", "main"));
    }
}
