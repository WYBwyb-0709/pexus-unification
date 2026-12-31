//! # pexus-plugin
//!
//! 插件系统（§2.2 / §5）：Genome 权威格式、生命周期、热挂载可逆、事务化注册。
//! Core 只强制契约；本模块提供安装/卸载/签名/血缘等 Edge 能力。

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::genome::{Epoch, Genome, GenomeStatus, LoadDecision, PluginHandle};
use pexus_types::{new_id, Mode, PexusError, Result};

/// 签名器：由用户本地密钥或官方密钥实现。
pub trait Signer: Send + Sync {
    fn sign(&self, genome: &Genome) -> Result<String>;
    fn verify(&self, genome: &Genome, signature: &str) -> Result<()>;
}

/// 演示签名器：sha256(code_hash + id)，仅用于开发，不代表安全检查。
pub struct DevSigner;
impl Signer for DevSigner {
    fn sign(&self, genome: &Genome) -> Result<String> {
        use sha2::{Digest, Sha256};
        let body = format!("{}:{}:{}", genome.id, genome.version, genome.compute_hash());
        Ok(hex::encode(Sha256::digest(body.as_bytes())))
    }
    fn verify(&self, genome: &Genome, signature: &str) -> Result<()> {
        if signature != &self.sign(genome)? {
            return Err(PexusError::Contract("签名验证失败".into()));
        }
        Ok(())
    }
}

/// 卸载钩子：只撤销注册，不撤销现实副作用。
#[derive(Clone)]
pub struct Disposer {
    pub id: String,
    pub description: String,
    pub callback: Arc<dyn Fn() -> Result<()> + Send + Sync>,
}

impl std::fmt::Debug for Disposer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disposer")
            .field("id", &self.id)
            .field("description", &self.description)
            .finish()
    }
}

/// 审批回调（Ported/Forged/Unsigned 插件安装时需要）。
pub trait InstallApprover: Send + Sync {
    fn approve(&self, genome: &Genome, decision: &LoadDecision) -> Result<bool>;
}

/// 插件运行时。
pub struct PluginRuntime {
    genomes: RwLock<BTreeMap<String, Genome>>,
    handles: RwLock<BTreeMap<String, PluginHandle>>,
    disposers: RwLock<BTreeMap<String, Vec<Disposer>>>,
    signer: Arc<dyn Signer>,
    approver: Option<Arc<dyn InstallApprover>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
    epoch: RwLock<Epoch>,
}

impl PluginRuntime {
    pub fn new(signer: Arc<dyn Signer>) -> Self {
        Self {
            genomes: RwLock::new(BTreeMap::new()),
            handles: RwLock::new(BTreeMap::new()),
            disposers: RwLock::new(BTreeMap::new()),
            signer,
            approver: None,
            event_sink: RwLock::new(None),
            epoch: RwLock::new(Epoch(0)),
        }
    }

    pub fn with_approver(mut self, approver: Arc<dyn InstallApprover>) -> Self {
        self.approver = Some(approver);
        self
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    fn emit(&self, event_type: EventType, payload: serde_json::Value) {
        if let Some(sink) = self.event_sink.read().clone() {
            let ctx = CausationContext::default();
            sink(RawEvent::new(event_type, &ctx.session, &new_id(), payload).inherit(&ctx));
        }
    }

    pub fn epoch(&self) -> Epoch {
        *self.epoch.read()
    }

    /// 使用运行时配置的签名器签名基因组。
    pub fn sign(&self, genome: &Genome) -> Result<String> {
        self.signer.sign(genome)
    }

    /// 安装基因组。验证、审批、签名、事务化挂载。
    pub fn install(&self, mut genome: Genome, mode: Mode) -> Result<PluginHandle> {
        genome.validate()?;
        let decision = genome.load_decision(mode);
        match &decision {
            LoadDecision::Deny(reason) => return Err(PexusError::Permission(reason.clone())),
            LoadDecision::RequireApproval(reason) => {
                let approved = self
                    .approver
                    .as_ref()
                    .ok_or_else(|| PexusError::Policy(format!("需要审批但审批器缺失: {reason}")))?
                    .approve(&genome, &decision)?;
                if !approved {
                    return Err(PexusError::Policy("审批未通过".into()));
                }
            }
            LoadDecision::Allow => {}
        }
        if genome.signature != pexus_types::genome::Signature::Signed {
            return Err(PexusError::Contract("插件必须签名后才能安装".into()));
        }
        // [v0.17.0 High] 声明 signed 但省略 signature_value 时，旧实现整段跳过验签
        // （YAML 只需写 `signature: signed` 即可安装任意未验签插件）。
        // 缺失签名值必须按未签名处理：fail-closed。
        let sig = genome.signature_value.as_deref().ok_or_else(|| {
            PexusError::Contract("插件声明已签名但缺少签名值（signature_value）".into())
        })?;
        if sig.trim().is_empty() {
            return Err(PexusError::Contract(
                "插件签名值为空（signature_value）".into(),
            ));
        }
        self.signer.verify(&genome, sig)?;
        if self.genomes.read().contains_key(&genome.id) {
            return Err(PexusError::Conflict(format!("插件已安装: {}", genome.id)));
        }
        genome.status = GenomeStatus::Installed;
        let epoch = self.epoch.read().bump();
        let handle = PluginHandle {
            id: genome.id.clone(),
            version: genome.version.clone(),
            epoch,
            disposers: Vec::new(),
            mounted_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        self.genomes
            .write()
            .insert(genome.id.clone(), genome.clone());
        self.handles
            .write()
            .insert(genome.id.clone(), handle.clone());
        *self.epoch.write() = epoch;
        self.emit(
            EventType::PluginMount,
            serde_json::to_value(&genome).unwrap_or_default(),
        );
        Ok(handle)
    }

    /// 激活插件（进入 Active 状态，注册工具由 Core Registry 完成）。
    pub fn activate(&self, id: &str) -> Result<()> {
        let mut genomes = self.genomes.write();
        let g = genomes
            .get_mut(id)
            .ok_or_else(|| PexusError::NotFound("插件不存在".into()))?;
        if g.status != GenomeStatus::Installed && g.status != GenomeStatus::Signed {
            return Err(PexusError::Conflict("插件状态不可激活".into()));
        }
        g.status = GenomeStatus::Active;
        Ok(())
    }

    /// 注册卸载钩子（返回 disposer id）。
    pub fn register_disposer(
        &self,
        plugin: &str,
        description: impl Into<String>,
        callback: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) -> Result<String> {
        if !self.handles.read().contains_key(plugin) {
            return Err(PexusError::NotFound("插件未挂载".into()));
        }
        let id = new_id();
        let d = Disposer {
            id: id.clone(),
            description: description.into(),
            callback: Arc::new(callback),
        };
        self.disposers
            .write()
            .entry(plugin.to_string())
            .or_default()
            .push(d);
        self.handles
            .write()
            .get_mut(plugin)
            .unwrap()
            .disposers
            .push(id.clone());
        Ok(id)
    }

    /// 卸载：按注册逆序调用 disposer；部分失败记录但继续。
    pub fn unmount(&self, id: &str, reason: &str) -> Result<Vec<String>> {
        let genomes = self.genomes.read().clone();
        let genome = genomes
            .get(id)
            .ok_or_else(|| PexusError::NotFound("插件不存在".into()))?;
        let disposers = self.disposers.write().remove(id).unwrap_or_default();
        let mut errors = Vec::new();
        for d in disposers.into_iter().rev() {
            if let Err(e) = (d.callback)() {
                errors.push(format!("{}: {}", d.description, e));
            }
        }
        self.handles.write().remove(id);
        drop(genomes);
        self.genomes.write().remove(id);
        let epoch = self.epoch.read().bump();
        *self.epoch.write() = epoch;
        self.emit(
            EventType::PluginUnmount,
            serde_json::json!({"plugin": id, "reason": reason, "errors": errors}),
        );
        Ok(errors)
    }

    pub fn get(&self, id: &str) -> Option<Genome> {
        self.genomes.read().get(id).cloned()
    }

    pub fn list(&self) -> Vec<Genome> {
        self.genomes.read().values().cloned().collect()
    }

    pub fn active(&self) -> Vec<Genome> {
        self.genomes
            .read()
            .values()
            .filter(|g| g.status == GenomeStatus::Active)
            .cloned()
            .collect()
    }

    /// 标记 Deprecated：不再加载但已激活实例可运行到会话结束。
    pub fn deprecate(&self, id: &str) -> Result<()> {
        let mut g = self.genomes.write();
        let genome = g
            .get_mut(id)
            .ok_or_else(|| PexusError::NotFound("插件不存在".into()))?;
        genome.status = GenomeStatus::Deprecated;
        Ok(())
    }

    /// 归档：保留血缘与签名状态。
    pub fn archive(&self, id: &str) -> Result<()> {
        let mut g = self.genomes.write();
        let genome = g
            .get_mut(id)
            .ok_or_else(|| PexusError::NotFound("插件不存在".into()))?;
        genome.status = GenomeStatus::Archived;
        Ok(())
    }
}

/// defineGenome 构建器：YAML 基因组的 TypeScript 构建器语义的 Rust 对应。
pub struct GenomeBuilder {
    genome: Genome,
}

impl GenomeBuilder {
    pub fn new(id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            genome: Genome {
                genome: 1,
                id: id.into(),
                version: version.into(),
                origin: pexus_types::genome::Origin::Native,
                signature: pexus_types::genome::Signature::Unsigned,
                risk: pexus_types::genome::Risk::Normal,
                allowed_modes: vec![Mode::Standard],
                capabilities: Default::default(),
                permissions: Vec::new(),
                dependencies: Default::default(),
                tests: Default::default(),
                migration: None,
                lineage: None,
                code_hash: None,
                signature_value: None,
                status: GenomeStatus::Draft,
            },
        }
    }

    pub fn origin(mut self, origin: pexus_types::genome::Origin) -> Self {
        self.genome.origin = origin;
        self
    }
    pub fn risk(mut self, risk: pexus_types::genome::Risk) -> Self {
        self.genome.risk = risk;
        self
    }
    pub fn modes(mut self, modes: Vec<Mode>) -> Self {
        self.genome.allowed_modes = modes;
        self
    }
    pub fn permission(mut self, permission: impl Into<String>) -> Self {
        self.genome.permissions.push(permission.into());
        self
    }
    pub fn tool(mut self, name: impl Into<String>, schema: impl Into<String>) -> Self {
        self.genome
            .capabilities
            .tools
            .push(pexus_types::genome::ToolDecl {
                name: name.into(),
                schema: schema.into(),
                reversible: true,
                read_only: false,
            });
        self
    }
    pub fn lineage(mut self, forged_by: impl Into<String>) -> Self {
        self.genome.lineage = Some(pexus_types::genome::Lineage {
            parent: None,
            forged_by: Some(forged_by.into()),
            forged_at: Some(chrono::Utc::now().to_rfc3339()),
            generation: 0,
        });
        self
    }
    pub fn build(self) -> Genome {
        self.genome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_genome() -> Genome {
        let g = GenomeBuilder::new("pexus.tool.demo", "0.1.0")
            .tool("demo", "./schema.json")
            .permission("fs:read:${workspace_root}")
            .build();
        let signer = DevSigner;
        let mut g = g;
        g.signature = pexus_types::genome::Signature::Signed;
        g.signature_value = Some(signer.sign(&g).unwrap());
        g
    }

    #[test]
    fn install_signed_native() {
        let rt = PluginRuntime::new(Arc::new(DevSigner));
        let h = rt.install(signed_genome(), Mode::Standard).unwrap();
        assert_eq!(h.id, "pexus.tool.demo");
        assert_eq!(rt.epoch().0, 1);
        rt.activate(&h.id).unwrap();
        assert_eq!(rt.active().len(), 1);
    }

    /// [v0.17.0 High] 只写 `signature: signed`、不给 signature_value 时，
    /// 旧实现会整段跳过验签 → 任意未签名插件可被安装。
    #[test]
    fn signed_without_signature_value_is_rejected() {
        let rt = PluginRuntime::new(Arc::new(DevSigner));
        let mut g = signed_genome();
        g.signature = pexus_types::genome::Signature::Signed;
        g.signature_value = None;
        assert!(
            rt.install(g, Mode::Standard).is_err(),
            "声明已签名但缺签名值必须拒绝（fail-closed）"
        );
    }

    /// [v0.17.0 High] 空字符串签名值同样必须拒绝。
    #[test]
    fn empty_signature_value_is_rejected() {
        let rt = PluginRuntime::new(Arc::new(DevSigner));
        let mut g = signed_genome();
        g.signature = pexus_types::genome::Signature::Signed;
        g.signature_value = Some("   ".into());
        assert!(rt.install(g, Mode::Standard).is_err());
    }

    #[test]
    fn unsigned_requires_approver() {
        let rt = PluginRuntime::new(Arc::new(DevSigner));
        let mut g = signed_genome();
        g.signature = pexus_types::genome::Signature::Unsigned;
        assert!(rt.install(g, Mode::Standard).is_err());
    }

    #[test]
    fn disposers_reverse_order() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let rt = PluginRuntime::new(Arc::new(DevSigner));
        let h = rt.install(signed_genome(), Mode::Standard).unwrap();
        let order = Arc::new(AtomicUsize::new(0));
        for i in 0..3 {
            let o = order.clone();
            rt.register_disposer(&h.id, format!("d{i}"), move || {
                o.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .unwrap();
        }
        rt.unmount(&h.id, "test").unwrap();
        assert_eq!(order.load(Ordering::SeqCst), 3);
        assert!(rt.get(&h.id).is_none());
    }
}
