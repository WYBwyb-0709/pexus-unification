//! Tool Catalog：PTC 渐进暴露的核心实现（§2.1 / §4.2）。

use parking_lot::RwLock;
use std::collections::{BTreeMap, BTreeSet};

use pexus_types::tool::{relevance, CatalogHit, CatalogSearch, SideEffect, ToolDescriptor};
use pexus_types::{Mode, Result, SessionId};

/// 会话能力快照：会话创建时锁定，标准模式默认不自动刷新。
#[derive(Debug, Clone)]
pub struct CapabilitySnapshot {
    pub tool_names: BTreeSet<String>,
    pub epoch: u64,
}

/// 会话可见性状态：PTC 展开在当前会话叠加。
#[derive(Debug, Clone, Default)]
struct SessionVisibility {
    expanded: BTreeSet<String>,
    // 会话结束后收缩：由 Core 调用 shrink。
}

/// 元工具（始终可见，属于 Core 契约的一部分，不是普通插件工具）。
pub fn meta_tools() -> Vec<ToolDescriptor> {
    let names = [
        ("guide.get", "加载 Pexus Unification Guide", true),
        ("ask", "向用户提问或请求审批", true),
        ("tool.search", "搜索工具目录（PTC 元工具）", true),
        ("tool.describe", "描述工具详情（PTC 元工具）", true),
        ("tool.enable", "在当前会话展开工具（PTC 元工具）", true),
        ("tool.disable", "在当前会话收缩工具（PTC 元工具）", true),
    ];
    names
        .into_iter()
        .map(|(name, desc, core)| ToolDescriptor {
            name: name.into(),
            plugin: "pexus.core".into(),
            schema: pexus_types::tool::ToolSchema {
                name: name.into(),
                description: desc.into(),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
                required: vec![],
                source: None,
            },
            permissions: vec![],
            side_effect: SideEffect::None,
            reversibility: pexus_types::tool::Reversibility::Full,
            tags: vec!["core".into(), "meta".into()],
            enabled: true,
            core,
        })
        .collect()
}

/// Tool Catalog。索引由 Core 在 Registry 提交后重建。
pub struct ToolCatalog {
    /// 当前全局工具（来自 Registry）。
    tools: RwLock<BTreeMap<String, ToolDescriptor>>,
    /// 会话状态。
    sessions: RwLock<BTreeMap<SessionId, SessionVisibility>>,
    /// 会话创建时锁定的快照（独立保存，便于刷新检查）。
    snapshots: RwLock<BTreeMap<SessionId, CapabilitySnapshot>>,
    meta: Vec<ToolDescriptor>,
}

impl Default for ToolCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolCatalog {
    pub fn new() -> Self {
        Self {
            tools: RwLock::new(BTreeMap::new()),
            sessions: RwLock::new(BTreeMap::new()),
            snapshots: RwLock::new(BTreeMap::new()),
            meta: meta_tools(),
        }
    }

    /// 用最新 Registry 工具集重建索引。
    pub fn rebuild(&self, tools: Vec<ToolDescriptor>) {
        let mut map = BTreeMap::new();
        for t in tools {
            map.insert(t.name.clone(), t);
        }
        *self.tools.write() = map;
    }

    /// 初始化会话：锁定能力快照（默认取当前已启用工具）。刷新已存在会话不覆盖快照。
    pub fn init_session(&self, session: &str, epoch: u64) {
        let snapshot = CapabilitySnapshot {
            tool_names: self
                .tools
                .read()
                .values()
                .filter(|t| t.enabled)
                .map(|t| t.name.clone())
                .collect(),
            epoch,
        };
        let mut sessions = self.sessions.write();
        sessions
            .entry(session.to_string())
            .or_insert_with(SessionVisibility::default);
        self.snapshots
            .write()
            .entry(session.to_string())
            .or_insert(snapshot);
    }

    pub fn snapshot(&self, session: &str) -> Option<CapabilitySnapshot> {
        self.snapshots.read().get(session).cloned()
    }

    /// 刷新会话快照（显式操作，标准模式默认不自动刷新）。
    pub fn refresh_snapshot(&self, session: &str, epoch: u64) {
        let snapshot = CapabilitySnapshot {
            tool_names: self
                .tools
                .read()
                .values()
                .filter(|t| t.enabled)
                .map(|t| t.name.clone())
                .collect(),
            epoch,
        };
        self.snapshots.write().insert(session.to_string(), snapshot);
        self.sessions
            .write()
            .entry(session.to_string())
            .or_default()
            .expanded
            .clear();
    }

    /// 会话结束收缩：清空 PTC 展开。
    pub fn shrink(&self, session: &str) {
        if let Some(s) = self.sessions.write().get_mut(session) {
            s.expanded.clear();
        }
    }

    /// 当前会话可见工具集。
    pub fn visible_tools(&self, session: &str, mode: Mode) -> Vec<ToolDescriptor> {
        let tools = self.tools.read();
        let snap = self.snapshots.read().get(session).cloned();
        let expanded = self
            .sessions
            .read()
            .get(session)
            .map(|s| s.expanded.clone())
            .unwrap_or_default();
        let mut out: Vec<ToolDescriptor> = self.meta.clone();

        match mode {
            Mode::Standard | Mode::Creative | Mode::Benchmark => {
                if let Some(snap) = snap {
                    for name in &snap.tool_names {
                        if let Some(t) = tools.get(name) {
                            if t.enabled {
                                out.push(t.clone());
                            }
                        }
                    }
                } else {
                    for t in tools.values().filter(|t| t.enabled) {
                        out.push(t.clone());
                    }
                }
                // PTC 展开在切回标准模式时不再可见（可见工具集重算）。
            }
            Mode::Ptc => {
                // PTC 初始只暴露元工具 + 少量只读工具。
                for t in tools.values().filter(|t| t.enabled && t.core) {
                    out.push(t.clone());
                }
                for name in &expanded {
                    if let Some(t) = tools.get(name) {
                        if t.enabled {
                            out.push(t.clone());
                        }
                    }
                }
            }
        }
        out
    }

    /// 搜索工具目录（PTC 元工具实现）。
    pub fn search(&self, session: &str, mode: Mode, query: &CatalogSearch) -> Vec<CatalogHit> {
        let visible = self.visible_tools(session, mode);
        let mut hits: Vec<CatalogHit> = visible
            .iter()
            .filter(|t| !t.core)
            .filter(|t| query.include_write || t.is_read_only())
            .filter(|t| query.tags.is_empty() || query.tags.iter().any(|tag| t.tags.contains(tag)))
            .map(|t| CatalogHit {
                name: t.name.clone(),
                score: relevance(t, &query.query),
                description: t.schema.description.clone(),
                tags: t.tags.clone(),
                side_effect: t.side_effect,
                reversibility: t.reversibility,
                permissions: t.permissions.iter().map(|p| p.to_string()).collect(),
            })
            .filter(|h| h.score > 0.0)
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(query.limit);
        hits
    }

    pub fn describe(&self, session: &str, mode: Mode, name: &str) -> Option<ToolDescriptor> {
        self.visible_tools(session, mode)
            .into_iter()
            .find(|t| t.name == name)
    }

    /// 在会话中展开工具（仅 PTC 有效，其他模式拒绝）。
    pub fn enable(&self, session: &str, mode: Mode, name: &str) -> Result<()> {
        if mode != Mode::Ptc {
            return Err(pexus_types::PexusError::Contract(
                "工具展开仅在 PTC 模式有效".into(),
            ));
        }
        let found = self.tools.read().get(name).cloned();
        match found {
            None => {
                return Err(pexus_types::PexusError::NotFound(format!(
                    "工具不存在: {name}"
                )));
            }
            Some(t) if !t.enabled => {
                return Err(pexus_types::PexusError::Permission(format!(
                    "工具已禁用，不能展开: {name}"
                )));
            }
            _ => {}
        }
        self.sessions
            .write()
            .entry(session.to_string())
            .or_default()
            .expanded
            .insert(name.to_string());
        Ok(())
    }

    pub fn disable(&self, session: &str, mode: Mode, name: &str) -> Result<()> {
        if mode != Mode::Ptc {
            return Err(pexus_types::PexusError::Contract(
                "工具收缩仅在 PTC 模式有效".into(),
            ));
        }
        if let Some(s) = self.sessions.write().get_mut(session) {
            s.expanded.remove(name);
        }
        Ok(())
    }

    pub fn expanded(&self, session: &str) -> Vec<String> {
        self.sessions
            .read()
            .get(session)
            .map(|s| s.expanded.iter().cloned().collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_types::tool::{Reversibility, ToolSchema};
    use pexus_types::Permission;

    fn tool(name: &str, core: bool, read_only: bool) -> ToolDescriptor {
        ToolDescriptor {
            name: name.into(),
            plugin: "p".into(),
            schema: ToolSchema {
                name: name.into(),
                description: format!("about {name}"),
                parameters: serde_json::json!({}),
                required: vec![],
                source: None,
            },
            permissions: vec![Permission::new("fs:read:/w").unwrap()],
            side_effect: if read_only {
                SideEffect::Read
            } else {
                SideEffect::Write
            },
            reversibility: Reversibility::Full,
            tags: vec![name.into()],
            enabled: true,
            core,
        }
    }

    #[test]
    fn ptc_progressive_exposure() {
        let c = ToolCatalog::new();
        c.rebuild(vec![tool("git", false, true), tool("write", false, false)]);
        c.init_session("s", 1);
        let ptc = c.visible_tools("s", Mode::Ptc);
        assert!(!ptc.iter().any(|t| t.name == "git"));
        assert!(ptc.iter().any(|t| t.name == "tool.search"));
        c.enable("s", Mode::Ptc, "git").unwrap();
        let ptc = c.visible_tools("s", Mode::Ptc);
        assert!(ptc.iter().any(|t| t.name == "git"));
        // 标准模式看到快照全量
        let std = c.visible_tools("s", Mode::Standard);
        assert!(std.iter().any(|t| t.name == "write"));
        assert!(std.iter().any(|t| t.name == "git")); // 快照含全量
    }

    #[test]
    fn disabled_tool_cannot_be_enabled() {
        // 第三轮独立审查：已禁用工具不得进入 PTC 展开集。
        let c = ToolCatalog::new();
        let mut t = tool("broken", false, true);
        t.enabled = false;
        c.rebuild(vec![t]);
        c.init_session("s", 1);
        assert!(c.enable("s", Mode::Ptc, "broken").is_err());
        assert!(c.expanded("s").is_empty());
    }

    #[test]
    fn search_and_shrink() {
        let c = ToolCatalog::new();
        c.rebuild(vec![
            tool("git_summary", false, true),
            tool("write_file", false, false),
        ]);
        c.init_session("s", 1);
        let hits = c.search(
            "s",
            Mode::Standard,
            &CatalogSearch {
                query: "git".into(),
                tags: vec![],
                limit: 10,
                include_write: true,
            },
        );
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("git_summary"));
        c.enable("s", Mode::Ptc, "git_summary").unwrap();
        c.shrink("s");
        assert!(c.expanded("s").is_empty());
    }
}
