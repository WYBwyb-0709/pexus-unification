//! # pexus-forge
//!
//! 创造模式反身扩展（§2.4 / §7）。模型不修改 Core；只能在影子工作区生成基因组草案，
//! 经静态检查、隔离测试、展示、批准后签名安装，写 Ledger forge 分支。

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;
use pexus_plugin::{GenomeBuilder, PluginRuntime};
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::genome::{diff_summary, Genome, GenomeStatus, Origin, Signature};
use pexus_types::{new_id, Mode, PexusError, Result};

/// 沙箱规格（§7）。
#[derive(Debug, Clone)]
pub struct SandboxSpec {
    pub shadow_workspace: String,
    pub readonly_system_dirs: bool,
    pub network_default_deny: bool,
    pub egress_proxy: Option<String>,
    pub no_subprocess: bool,
    pub timeout_ms: u64,
    pub memory_mb: u64,
    pub cpu_percent: u64,
    pub high_risk_container: bool,
}

impl Default for SandboxSpec {
    fn default() -> Self {
        Self {
            shadow_workspace: String::new(),
            readonly_system_dirs: true,
            network_default_deny: true,
            egress_proxy: None,
            no_subprocess: true,
            timeout_ms: 30_000,
            memory_mb: 256,
            cpu_percent: 50,
            high_risk_container: false,
        }
    }
}

/// 检查结果。
#[derive(Debug, Clone, serde::Serialize)]
pub struct CheckResult {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

/// 草案。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Draft {
    pub id: String,
    pub intent: String,
    pub genome: Genome,
    pub forged_by: String,
    pub created_at_ms: i64,
    pub static_checks: Vec<CheckResult>,
    pub test_results: Vec<CheckResult>,
    pub diff: BTreeMap<String, String>,
    pub approved: bool,
}

impl Draft {
    pub fn all_passed(&self) -> bool {
        self.static_checks.iter().all(|c| c.passed) && self.test_results.iter().all(|c| c.passed)
    }
}

/// 隔离测试运行器（可替换为真实 worker/container）。
pub trait IsolatedTester: Send + Sync {
    fn run(&self, genome: &Genome, spec: &SandboxSpec) -> Result<Vec<CheckResult>>;
}

/// 默认测试器：执行结构化的权限边界与功能断言。
pub struct StructuralTester;
impl IsolatedTester for StructuralTester {
    fn run(&self, genome: &Genome, spec: &SandboxSpec) -> Result<Vec<CheckResult>> {
        let mut out = Vec::new();
        out.push(CheckResult {
            name: "functional".into(),
            passed: !genome.capabilities.tools.is_empty(),
            detail: format!("工具数: {}", genome.capabilities.tools.len()),
        });
        out.push(CheckResult {
            name: "permission_boundary".into(),
            passed: genome.permissions.iter().all(|p| {
                !p.contains("..") && !p.starts_with("shell:sudo") && !p.contains("opaque")
            }),
            detail: "拒绝 ..、sudo、opaque 越权".into(),
        });
        out.push(CheckResult {
            name: "network_policy".into(),
            passed: spec.network_default_deny,
            detail: "网络默认禁用".into(),
        });
        out.push(CheckResult {
            name: "resource_limits".into(),
            passed: spec.memory_mb <= 256 && spec.timeout_ms <= 30_000,
            detail: format!("{}MB / {}ms", spec.memory_mb, spec.timeout_ms),
        });
        Ok(out)
    }
}

/// 批准回调。
pub trait ForgeApprover: Send + Sync {
    fn approve(&self, draft: &Draft) -> Result<bool>;
}

/// Forge 引擎。
pub struct Forge {
    runtime: Arc<PluginRuntime>,
    tester: Arc<dyn IsolatedTester>,
    approver: Option<Arc<dyn ForgeApprover>>,
    sandbox: SandboxSpec,
    drafts: RwLock<BTreeMap<String, Draft>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
}

impl Forge {
    pub fn new(runtime: Arc<PluginRuntime>) -> Self {
        Self {
            runtime,
            tester: Arc::new(StructuralTester),
            approver: None,
            sandbox: SandboxSpec::default(),
            drafts: RwLock::new(BTreeMap::new()),
            event_sink: RwLock::new(None),
        }
    }

    pub fn with_tester(mut self, tester: Arc<dyn IsolatedTester>) -> Self {
        self.tester = tester;
        self
    }
    pub fn with_approver(mut self, approver: Arc<dyn ForgeApprover>) -> Self {
        self.approver = Some(approver);
        self
    }
    pub fn with_sandbox(mut self, sandbox: SandboxSpec) -> Self {
        self.sandbox = sandbox;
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

    /// 静态检查：AST + 能力比对 + 依赖检查（仅辅助）。
    pub fn static_check(&self, genome: &Genome) -> Vec<CheckResult> {
        let mut out = Vec::new();
        out.push(CheckResult {
            name: "structure".into(),
            passed: genome.validate().is_ok(),
            detail: "genome 版本/字段完整性".into(),
        });
        out.push(CheckResult {
            name: "core_immutability".into(),
            passed: !genome.id.starts_with("pexus.core")
                && !genome
                    .permissions
                    .iter()
                    .any(|p| p.starts_with("pexus:core")),
            detail: "模型不得修改 Core".into(),
        });
        out.push(CheckResult {
            name: "capability_comparison".into(),
            passed: genome
                .capabilities
                .tools
                .iter()
                .all(|t| !t.name.starts_with("guide.")),
            detail: "不得覆盖 Core 元工具".into(),
        });
        out.push(CheckResult {
            name: "dependencies".into(),
            passed: genome
                .dependencies
                .plugins
                .iter()
                .all(|p| self.runtime.get(p).is_some()),
            detail: "依赖插件已安装".into(),
        });
        out
    }

    /// 意图 → 影子工作区生成基因组草案。
    pub fn draft(&self, intent: impl Into<String>, forged_by: impl Into<String>) -> Result<Draft> {
        let intent: String = intent.into();
        let forged_by: String = forged_by.into();
        let name = slug(&intent);
        let genome = GenomeBuilder::new(format!("pexus.forged.{name}"), "0.1.0")
            .origin(Origin::Forged)
            .risk(pexus_types::genome::Risk::Normal)
            .modes(vec![Mode::Standard, Mode::Creative])
            .tool(&name, format!("./schema/{name}.json"))
            .lineage(forged_by.clone())
            .build();
        let static_checks = self.static_check(&genome);
        let diff = diff_summary(
            &GenomeBuilder::new("pexus.forged.none", "0.0.0").build(),
            &genome,
        );
        let draft = Draft {
            id: new_id(),
            intent,
            genome,
            forged_by,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
            static_checks,
            test_results: Vec::new(),
            diff,
            approved: false,
        };
        self.drafts.write().insert(draft.id.clone(), draft.clone());
        self.emit(
            EventType::ForgeDraft,
            serde_json::json!({
                "draft_id": draft.id, "intent": draft.intent, "forged_by": draft.forged_by,
            }),
        );
        Ok(draft)
    }

    /// 隔离测试。
    ///
    /// [v0.17.0 Medium] 外部 tester 回调不得在持有 `drafts` 写锁时调用：
    /// 运行器若需要读回草案（例如展示 diff）会因 parking_lot 锁非重入而永久阻塞，
    /// 且测试期间所有草案操作都会被卡住。改为「取快照 → 释放锁 → 回调 → 回写」。
    pub fn test(&self, draft_id: &str) -> Result<Draft> {
        let genome = {
            let drafts = self.drafts.read();
            drafts
                .get(draft_id)
                .ok_or_else(|| PexusError::NotFound("草案不存在".into()))?
                .genome
                .clone()
        };
        let results = self.tester.run(&genome, &self.sandbox)?;
        let mut drafts = self.drafts.write();
        let draft = drafts
            .get_mut(draft_id)
            .ok_or_else(|| PexusError::NotFound("草案已不存在".into()))?;
        draft.test_results = results;
        Ok(draft.clone())
    }

    /// 展示 diff/权限/风险/血缘/测试。
    pub fn present(&self, draft_id: &str) -> Result<serde_json::Value> {
        let drafts = self.drafts.read();
        let d = drafts
            .get(draft_id)
            .ok_or_else(|| PexusError::NotFound("草案不存在".into()))?;
        Ok(serde_json::json!({
            "id": d.id,
            "intent": d.intent,
            "diff": d.diff,
            "permissions": d.genome.permissions,
            "risk": d.genome.risk,
            "origin": d.genome.origin,
            "lineage": d.genome.lineage,
            "static_checks": d.static_checks,
            "test_results": d.test_results,
            "all_passed": d.all_passed(),
        }))
    }

    /// 用户批准 → 签名安装热挂载 → 写 Ledger forge 分支。
    ///
    /// [v0.17.0 Medium] 审批回调不得在持有 `drafts` 写锁时调用：审批器最自然的实现
    /// 就是调用 `present(draft_id)` 展示 diff/风险 —— 持锁回调会自我死锁。
    pub fn approve_and_install(&self, draft_id: &str) -> Result<Genome> {
        let snapshot = {
            let drafts = self.drafts.read();
            let draft = drafts
                .get(draft_id)
                .ok_or_else(|| PexusError::NotFound("草案不存在".into()))?;
            if !draft.all_passed() {
                return Err(PexusError::Contract("草案未通过检查/测试，拒绝安装".into()));
            }
            draft.clone()
        };
        let approved = match &self.approver {
            Some(a) => a.approve(&snapshot)?,
            None => false,
        };
        if !approved {
            return Err(PexusError::Policy("用户未批准".into()));
        }
        {
            let mut drafts = self.drafts.write();
            if let Some(draft) = drafts.get_mut(draft_id) {
                draft.approved = true;
            }
        }
        let mut genome = snapshot.genome.clone();
        genome.status = GenomeStatus::Signed;
        genome.signature = Signature::Signed;
        let signature = self.runtime.sign(&genome)?;
        genome.signature_value = Some(signature);
        self.runtime.install(genome.clone(), Mode::Creative)?;
        self.runtime.activate(&genome.id)?;
        self.emit(
            EventType::Merge,
            serde_json::json!({
                "branch": "forge", "draft_id": draft_id, "plugin": genome.id, "approved": true,
            }),
        );
        Ok(genome)
    }

    pub fn drafts(&self) -> Vec<Draft> {
        self.drafts.read().values().cloned().collect()
    }

    /// 创造模式切回：未批准草案销毁，已批准插件保留。
    pub fn on_leave_creative(&self) -> usize {
        let mut drafts = self.drafts.write();
        let before = drafts.len();
        drafts.retain(|_, d| d.approved);
        before - drafts.len()
    }

    /// 自修复与镜像治理：检测到 mirror_gap 后生成适配草案。
    pub fn mirror_gap_draft(&self, source: &str, api: &str) -> Result<Draft> {
        self.draft(
            format!("adapt mirror gap for {source}:{api}"),
            "model:mirror-guard",
        )
    }
}

fn slug(s: &str) -> String {
    s.to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .trim_matches('_')
        .chars()
        .take(32)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_plugin::DevSigner;

    struct ApproveAll;
    impl ForgeApprover for ApproveAll {
        fn approve(&self, _: &Draft) -> Result<bool> {
            Ok(true)
        }
    }

    struct ApproveInstall;
    impl pexus_plugin::InstallApprover for ApproveInstall {
        fn approve(&self, _: &Genome, _: &pexus_types::genome::LoadDecision) -> Result<bool> {
            Ok(true)
        }
    }

    fn forge() -> Forge {
        let runtime = Arc::new(
            PluginRuntime::new(Arc::new(DevSigner)).with_approver(Arc::new(ApproveInstall)),
        );
        Forge::new(runtime).with_approver(Arc::new(ApproveAll))
    }

    #[test]
    fn full_reflexive_flow() {
        let f = forge();
        let draft = f
            .draft("summarize git changes", "model:local/agent-7")
            .unwrap();
        assert_eq!(draft.genome.origin, Origin::Forged);
        let draft = f.test(&draft.id).unwrap();
        assert!(draft.all_passed());
        let present = f.present(&draft.id).unwrap();
        assert!(present["all_passed"].as_bool().unwrap());
        let genome = f.approve_and_install(&draft.id).unwrap();
        assert_eq!(genome.status, GenomeStatus::Signed);
        assert_eq!(f.runtime.active().len(), 1);
    }

    #[test]
    fn unapproved_drafts_destroyed_on_leave() {
        let f = forge();
        let d = f.draft("temp tool", "model:x").unwrap();
        assert_eq!(f.on_leave_creative(), 1);
        assert!(f.get_draft(&d.id).is_none());
    }
}

impl Forge {
    fn get_draft(&self, id: &str) -> Option<Draft> {
        self.drafts.read().get(id).cloned()
    }
}
