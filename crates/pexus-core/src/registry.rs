//! Registry：事务化注册、epoch 管理、热挂载可逆。

use parking_lot::RwLock;
use std::collections::{BTreeMap, BTreeSet};

use pexus_types::genome::{Epoch, Genome, LoadDecision, RegistryCommit, RegistryOp};
use pexus_types::tool::{Reversibility, SideEffect, ToolDescriptor, ToolSchema};
use pexus_types::{Mode, PexusError, Result};

/// 注册表快照（用于事务回滚）。
#[derive(Clone, Default)]
struct Snapshot {
    plugins: BTreeMap<String, Genome>,
    tools: BTreeMap<String, ToolDescriptor>,
    enabled: BTreeSet<String>,
}

/// 注册表内部状态：快照与 epoch 必须由同一把锁保护，保证读者不会看到
/// "新 registry + 旧 epoch" 的撕裂状态，也保证 commit 的读-改-写原子。[gpt-5.5 审查 #3/#4]
struct RegistryState {
    snapshot: Snapshot,
    epoch: Epoch,
}

/// Registry：全局持久能力集。
pub struct Registry {
    inner: RwLock<RegistryState>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(RegistryState {
                snapshot: Snapshot::default(),
                epoch: Epoch(0),
            }),
        }
    }

    pub fn epoch(&self) -> Epoch {
        self.inner.read().epoch
    }

    pub fn list_plugins(&self) -> Vec<Genome> {
        self.inner
            .read()
            .snapshot
            .plugins
            .values()
            .cloned()
            .collect()
    }

    pub fn get_plugin(&self, id: &str) -> Option<Genome> {
        self.inner.read().snapshot.plugins.get(id).cloned()
    }

    pub fn list_tools(&self) -> Vec<ToolDescriptor> {
        self.inner.read().snapshot.tools.values().cloned().collect()
    }

    pub fn get_tool(&self, name: &str) -> Option<ToolDescriptor> {
        self.inner.read().snapshot.tools.get(name).cloned()
    }

    pub fn enabled_tools(&self) -> Vec<ToolDescriptor> {
        let s = self.inner.read();
        s.snapshot
            .tools
            .values()
            .filter(|t| s.snapshot.enabled.contains(&t.name))
            .cloned()
            .collect()
    }

    /// 工具是否处于已启用状态（权威判定，避免依赖可能未同步的 catalog 可见性）。
    pub fn is_enabled(&self, name: &str) -> bool {
        let s = self.inner.read();
        s.snapshot.tools.contains_key(name) && s.snapshot.enabled.contains(name)
    }

    /// 从基因组构造工具描述符。schema 文件由上层按需读取填充。
    fn descriptors_from(genome: &Genome) -> Vec<ToolDescriptor> {
        genome
            .capabilities
            .tools
            .iter()
            .map(|t| {
                let schema = ToolSchema {
                    name: t.name.clone(),
                    description: format!("{} 提供的工具 {}", genome.id, t.name),
                    parameters: serde_json::json!({"type": "object", "properties": {}}),
                    required: vec![],
                    when_to_use: None,
                    examples: vec![],
                    side_effect_hint: None,
                    source: Some(t.schema.clone()),
                };
                ToolDescriptor {
                    name: t.name.clone(),
                    plugin: genome.id.clone(),
                    schema,
                    permissions: genome
                        .permissions
                        .iter()
                        .filter_map(|p| pexus_types::policy::Permission::parse(p).ok())
                        .collect(),
                    side_effect: if t.read_only {
                        SideEffect::Read
                    } else {
                        SideEffect::Write
                    },
                    reversibility: if t.reversible {
                        Reversibility::Full
                    } else {
                        Reversibility::None
                    },
                    tags: vec![genome.origin.as_str().to_string(), genome.id.clone()],
                    enabled: true,
                    core: false,
                }
            })
            .collect()
    }

    /// 原子提交注册事务。任一步失败则整体回滚，epoch 不变。
    ///
    /// 全程持有同一把 write lock，snapshot 读取与写回、epoch bump 在同一临界区内完成，
    /// 消除并发 commit 的 TOCTOU 丢更新与 state/epoch 撕裂。[gpt-5.5 审查 #3/#4]
    pub fn commit(&self, ops: Vec<RegistryOp>, mode: Mode) -> Result<RegistryCommit> {
        let mut state = self.inner.write();
        let before = state.epoch;
        let mut staged = state.snapshot.clone();

        for op in &ops {
            match op {
                RegistryOp::Mount { genome } => {
                    genome.validate()?;
                    if matches!(genome.load_decision(mode), LoadDecision::Deny(_)) {
                        return Err(PexusError::Permission(format!(
                            "插件 {} 在 {} 模式下不允许加载",
                            genome.id, mode
                        )));
                    }
                    if staged.plugins.contains_key(&genome.id) {
                        return Err(PexusError::Conflict(format!("插件已挂载: {}", genome.id)));
                    }
                    staged.plugins.insert(genome.id.clone(), genome.clone());
                    for d in Self::descriptors_from(genome) {
                        if staged.tools.contains_key(&d.name) {
                            return Err(PexusError::Conflict(format!("工具名冲突: {}", d.name)));
                        }
                        staged.enabled.insert(d.name.clone());
                        staged.tools.insert(d.name.clone(), d);
                    }
                }
                RegistryOp::Unmount { id } => {
                    let genome = staged
                        .plugins
                        .remove(id)
                        .ok_or_else(|| PexusError::NotFound(format!("插件未挂载: {id}")))?;
                    for t in &genome.capabilities.tools {
                        staged.tools.remove(&t.name);
                        staged.enabled.remove(&t.name);
                    }
                }
                RegistryOp::EnableTool { plugin, tool } => {
                    let d = staged
                        .tools
                        .get(tool)
                        .ok_or_else(|| PexusError::NotFound(format!("工具不存在: {tool}")))?;
                    if &d.plugin != plugin {
                        return Err(PexusError::Contract("工具不属于该插件".into()));
                    }
                    staged.enabled.insert(tool.clone());
                }
                RegistryOp::DisableTool { plugin, tool } => {
                    let d = staged
                        .tools
                        .get(tool)
                        .ok_or_else(|| PexusError::NotFound(format!("工具不存在: {tool}")))?;
                    if &d.plugin != plugin {
                        return Err(PexusError::Contract("工具不属于该插件".into()));
                    }
                    staged.enabled.remove(tool);
                }
            }
        }

        // 只有全部成功才一次性写回；任何提前 Err 都不会触碰真实状态（天然回滚）。
        state.snapshot = staged;
        let after = before.bump();
        state.epoch = after;

        Ok(RegistryCommit {
            tx_id: pexus_types::new_id(),
            epoch_before: before,
            epoch_after: after,
            ops,
            rolled_back: false,
        })
    }

    /// 只读事务：检查不产生副作用。
    pub fn can_mount(&self, genome: &Genome, mode: Mode) -> Result<()> {
        genome.validate()?;
        if genome.load_decision(mode).allowed() == false {
            return Err(PexusError::Permission("加载决策不允许".into()));
        }
        if self.get_plugin(&genome.id).is_some() {
            return Err(PexusError::Conflict("插件已存在".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_types::genome::ToolDecl;
    use pexus_types::genome::{
        Capabilities, Dependencies, Lineage, Migration, Origin, Risk, Signature, Tests,
    };

    fn genome(id: &str, tool: &str) -> Genome {
        Genome {
            genome: 1,
            id: id.into(),
            version: "0.1.0".into(),
            origin: Origin::Native,
            signature: Signature::Signed,
            risk: Risk::Normal,
            allowed_modes: vec![Mode::Standard, Mode::Creative],
            capabilities: Capabilities {
                tools: vec![ToolDecl {
                    name: tool.into(),
                    schema: "./schema.json".into(),
                    reversible: true,
                    read_only: true,
                }],
                skills: vec![],
            },
            permissions: vec![],
            dependencies: Dependencies::default(),
            tests: Tests::default(),
            migration: Option::<Migration>::None,
            lineage: Option::<Lineage>::None,
            code_hash: None,
            signature_value: None,
            status: pexus_types::genome::GenomeStatus::Draft,
        }
    }

    #[test]
    fn commit_bumps_epoch() {
        let r = Registry::new();
        assert_eq!(r.epoch().0, 0);
        let c = r
            .commit(
                vec![RegistryOp::Mount {
                    genome: genome("p1", "t1"),
                }],
                Mode::Standard,
            )
            .unwrap();
        assert_eq!(c.epoch_after.0, 1);
        assert_eq!(r.list_tools().len(), 1);
        assert!(r.enabled_tools().iter().any(|t| t.name == "t1"));
    }

    #[test]
    fn partial_failure_rolls_back() {
        let r = Registry::new();
        let ops = vec![
            RegistryOp::Mount {
                genome: genome("p1", "t1"),
            },
            RegistryOp::Mount {
                genome: genome("p2", "t1"),
            }, // 工具名冲突
        ];
        assert!(r.commit(ops, Mode::Standard).is_err());
        assert!(r.list_plugins().is_empty());
        assert_eq!(r.epoch().0, 0);
    }

    #[test]
    fn unmount_removes_tools() {
        let r = Registry::new();
        r.commit(
            vec![RegistryOp::Mount {
                genome: genome("p1", "t1"),
            }],
            Mode::Standard,
        )
        .unwrap();
        r.commit(
            vec![RegistryOp::Unmount { id: "p1".into() }],
            Mode::Standard,
        )
        .unwrap();
        assert!(r.list_tools().is_empty());
    }

    #[test]
    fn concurrent_commits_do_not_lose_updates() {
        // 回归 [gpt-5.5 #3/#4]：原实现 snapshot 读取与写回不在同一临界区，
        // 并发提交会基于同一快照、后写覆盖先写，且 epoch 重复。
        use std::sync::Arc;
        let r = Arc::new(Registry::new());
        let mut handles = Vec::new();
        for i in 0..8 {
            let r = r.clone();
            handles.push(std::thread::spawn(move || {
                r.commit(
                    vec![RegistryOp::Mount {
                        genome: genome(&format!("p{i}"), &format!("t{i}")),
                    }],
                    Mode::Standard,
                )
                .unwrap()
            }));
        }
        let commits: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(r.list_plugins().len(), 8, "并发提交的插件不应丢失");
        assert_eq!(r.list_tools().len(), 8, "并发提交的工具不应丢失");
        assert_eq!(r.epoch().0, 8, "epoch 应随每次成功提交递增");
        // 每个提交看到的 before/after 必须两两不同且相邻递增，不得重复。
        let mut pairs: Vec<(u64, u64)> = commits
            .iter()
            .map(|c| (c.epoch_before.0, c.epoch_after.0))
            .collect();
        pairs.sort_unstable();
        for (i, (before, after)) in pairs.iter().enumerate() {
            assert_eq!(*after, *before + 1);
            assert_eq!(*before, i as u64, "epoch 区间必须连续无重叠");
        }
    }
}
