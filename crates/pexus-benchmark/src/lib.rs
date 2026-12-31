//! # pexus-benchmark
//!
//! 基准测试模式与回归门禁（§4.4 / §17）。固定种子/快照/版本；影子工作区；
//! 网络 mock；不产生持久副作用；结果写 benchmark 分支。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::RwLock;
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::{new_id, PexusError, Result};

/// 单个用例结果。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CaseResult {
    pub name: String,
    pub latency_ms: f64,
    pub success: bool,
    pub tokens: u64,
    pub fps: Option<f64>,
    pub drop_rate: Option<f64>,
}

/// 套件运行结果。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SuiteResult {
    pub suite: String,
    pub seed: u64,
    pub snapshot: String,
    pub guide_version: String,
    pub ran_at_ms: i64,
    pub cases: Vec<CaseResult>,
    pub p95_latency_ms: f64,
    pub success_rate: f64,
    pub total_tokens: u64,
}

impl SuiteResult {
    pub fn summarize(&self) -> String {
        format!(
            "{}: p95={:.2}ms success={:.1}% tokens={} cases={}",
            self.suite,
            self.p95_latency_ms,
            self.success_rate * 100.0,
            self.total_tokens,
            self.cases.len()
        )
    }
}

/// 固定条件。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BenchmarkConfig {
    pub seed: u64,
    pub snapshot: String,
    pub tool_versions: BTreeMap<String, String>,
    pub guide_version: String,
    pub network: String, // "mock" | "replay" | "disabled"
    pub shadow_workspace: String,
}

impl Default for BenchmarkConfig {
    fn default() -> Self {
        Self {
            seed: 42,
            snapshot: "r1".into(),
            tool_versions: BTreeMap::new(),
            guide_version: "1".into(),
            network: "mock".into(),
            shadow_workspace: String::new(),
        }
    }
}

/// 用例执行器。
pub trait BenchCase: Send + Sync {
    fn name(&self) -> &str;
    fn run(&self, config: &BenchmarkConfig) -> Result<CaseResult>;
}

/// 简单函数式用例。
pub struct FnCase {
    name: String,
    f: Arc<dyn Fn(&BenchmarkConfig) -> Result<CaseResult> + Send + Sync>,
}

impl FnCase {
    pub fn new(
        name: impl Into<String>,
        f: impl Fn(&BenchmarkConfig) -> Result<CaseResult> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            f: Arc::new(f),
        }
    }
}

impl BenchCase for FnCase {
    fn name(&self) -> &str {
        &self.name
    }
    fn run(&self, config: &BenchmarkConfig) -> Result<CaseResult> {
        (self.f)(config)
    }
}

/// 套件。
pub struct Suite {
    pub name: String,
    cases: Vec<Arc<dyn BenchCase>>,
}

impl Suite {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            cases: Vec::new(),
        }
    }
    pub fn add(mut self, case: impl BenchCase + 'static) -> Self {
        self.cases.push(Arc::new(case));
        self
    }
}

/// 回归门禁判定。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Regression {
    pub metric: String,
    pub baseline: f64,
    pub current: f64,
    pub threshold: String,
    pub violated: bool,
}

/// 比较结果与门禁。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Comparison {
    pub regressions: Vec<Regression>,
    pub passed: bool,
}

/// 基准测试运行器。
pub struct BenchmarkRunner {
    suites: RwLock<BTreeMap<String, Suite>>,
    baselines: RwLock<BTreeMap<String, SuiteResult>>,
    results: RwLock<BTreeMap<String, SuiteResult>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
}

impl Default for BenchmarkRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl BenchmarkRunner {
    pub fn new() -> Self {
        Self {
            suites: RwLock::new(BTreeMap::new()),
            baselines: RwLock::new(BTreeMap::new()),
            results: RwLock::new(BTreeMap::new()),
            event_sink: RwLock::new(None),
        }
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    fn emit(&self, event_type: EventType, payload: serde_json::Value) {
        if let Some(sink) = self.event_sink.read().clone() {
            let ctx = CausationContext::root("benchmark", pexus_types::Mode::Benchmark);
            sink(RawEvent::new(event_type, &ctx.session, &new_id(), payload).inherit(&ctx));
        }
    }

    pub fn register(&self, suite: Suite) {
        self.suites.write().insert(suite.name.clone(), suite);
    }

    pub fn list(&self) -> Vec<String> {
        self.suites.read().keys().cloned().collect()
    }

    /// 运行套件（冻结条件）。
    pub fn run(&self, suite_name: &str, config: &BenchmarkConfig) -> Result<SuiteResult> {
        let suites = self.suites.read();
        let suite = suites
            .get(suite_name)
            .ok_or_else(|| PexusError::NotFound(format!("套件不存在: {suite_name}")))?;
        if config.network != "mock" && config.network != "replay" && config.network != "disabled" {
            return Err(PexusError::Config(
                "基准测试网络必须为 mock/replay/disabled".into(),
            ));
        }
        self.emit(
            EventType::BenchmarkRun,
            serde_json::to_value(config).unwrap_or_default(),
        );
        let mut cases = Vec::new();
        for case in &suite.cases {
            let started = Instant::now();
            let mut result = case.run(config)?;
            if result.latency_ms == 0.0 {
                result.latency_ms = started.elapsed().as_secs_f64() * 1000.0;
            }
            cases.push(result);
        }
        let mut latencies: Vec<f64> = cases.iter().map(|c| c.latency_ms).collect();
        latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = if latencies.is_empty() {
            0
        } else {
            (latencies.len() * 95 / 100).min(latencies.len() - 1)
        };
        let p95 = latencies.get(idx).copied().unwrap_or(0.0);
        let success_rate = if cases.is_empty() {
            0.0
        } else {
            cases.iter().filter(|c| c.success).count() as f64 / cases.len() as f64
        };
        // [v0.17.0 Medium] 旧实现写死 0 → compare() 的 token 门禁永久不触发。
        let total_tokens: u64 = cases.iter().map(|c| c.tokens).sum();
        let result = SuiteResult {
            suite: suite_name.into(),
            seed: config.seed,
            snapshot: config.snapshot.clone(),
            guide_version: config.guide_version.clone(),
            ran_at_ms: chrono::Utc::now().timestamp_millis(),
            cases,
            p95_latency_ms: p95,
            success_rate,
            total_tokens,
        };
        self.results
            .write()
            .insert(suite_name.into(), result.clone());
        self.emit(
            EventType::BenchmarkResult,
            serde_json::to_value(&result).unwrap_or_default(),
        );
        Ok(result)
    }

    pub fn set_baseline(&self, suite: &str, result: SuiteResult) {
        self.baselines.write().insert(suite.into(), result);
    }

    pub fn baseline(&self, suite: &str) -> Option<SuiteResult> {
        self.baselines.read().get(suite).cloned()
    }

    pub fn last(&self, suite: &str) -> Option<SuiteResult> {
        self.results.read().get(suite).cloned()
    }

    /// 回归门禁：P95 > 基线 20%、成功率下降 1%、token 上升 15%、帧率 <55 或掉帧 >5%。
    pub fn compare(&self, suite: &str) -> Result<Comparison> {
        let baseline = self
            .baselines
            .read()
            .get(suite)
            .cloned()
            .ok_or_else(|| PexusError::NotFound("未设置基线".into()))?;
        let current = self
            .results
            .read()
            .get(suite)
            .cloned()
            .ok_or_else(|| PexusError::NotFound("无运行结果".into()))?;
        let mut regressions = Vec::new();
        let latency_violated = current.p95_latency_ms > baseline.p95_latency_ms * 1.2;
        regressions.push(Regression {
            metric: "p95_latency_ms".into(),
            baseline: baseline.p95_latency_ms,
            current: current.p95_latency_ms,
            threshold: ">+20%".into(),
            violated: latency_violated,
        });
        let success_violated = baseline.success_rate - current.success_rate > 0.01;
        regressions.push(Regression {
            metric: "success_rate".into(),
            baseline: baseline.success_rate,
            current: current.success_rate,
            threshold: ">-1%".into(),
            violated: success_violated,
        });
        let token_violated = baseline.total_tokens > 0
            && current.total_tokens as f64 > baseline.total_tokens as f64 * 1.15;
        regressions.push(Regression {
            metric: "tokens".into(),
            baseline: baseline.total_tokens as f64,
            current: current.total_tokens as f64,
            threshold: ">+15%".into(),
            violated: token_violated,
        });
        for case in &current.cases {
            if let Some(fps) = case.fps {
                regressions.push(Regression {
                    metric: format!("{}.fps", case.name),
                    baseline: 55.0,
                    current: fps,
                    threshold: ">=55".into(),
                    violated: fps < 55.0,
                });
            }
            if let Some(drop) = case.drop_rate {
                regressions.push(Regression {
                    metric: format!("{}.drop_rate", case.name),
                    baseline: 0.05,
                    current: drop,
                    threshold: "<5%".into(),
                    violated: drop > 0.05,
                });
            }
        }
        let passed = regressions.iter().all(|r| !r.violated);
        Ok(Comparison {
            regressions,
            passed,
        })
    }

    pub fn export(&self, suite: &str) -> Result<String> {
        let result = self
            .results
            .read()
            .get(suite)
            .cloned()
            .ok_or_else(|| PexusError::NotFound("无运行结果".into()))?;
        serde_json::to_string_pretty(&result).map_err(|e| PexusError::Serialization(e.to_string()))
    }
}

/// 内置套件集合名称。
pub const BUILTIN_SUITES: &[&str] = &[
    "core",
    "tool",
    "plugin",
    "mirror",
    "ptc",
    "subagent",
    "model",
    "ledger",
    "unifychat",
    "remote",
    "motion",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn runner_with_suite() -> BenchmarkRunner {
        let r = BenchmarkRunner::new();
        r.register(Suite::new("core").add(FnCase::new("fast", |_| {
            Ok(CaseResult {
                name: "fast".into(),
                latency_ms: 1.0,
                success: true,
                tokens: 10,
                fps: None,
                drop_rate: None,
            })
        })));
        r
    }

    #[test]
    fn run_and_compare_pass() {
        let r = runner_with_suite();
        let result = r.run("core", &BenchmarkConfig::default()).unwrap();
        assert_eq!(result.cases.len(), 1);
        r.set_baseline("core", result.clone());
        r.run("core", &BenchmarkConfig::default()).unwrap();
        assert!(r.compare("core").unwrap().passed);
    }

    /// [v0.17.0 Medium] total_tokens 必须汇总各 case：写死 0 会让 token 回归门禁永久失效。
    #[test]
    fn total_tokens_are_aggregated_and_gate_fires() {
        let r = runner_with_suite();
        let baseline = r.run("core", &BenchmarkConfig::default()).unwrap();
        assert_eq!(baseline.total_tokens, 10, "必须累加 case 的 tokens");
        r.set_baseline("core", baseline.clone());

        // 当前 tokoken 比基线高 50% → 必须判为回归。
        let r2 = BenchmarkRunner::new();
        r2.register(Suite::new("core").add(FnCase::new("fast", |_| {
            Ok(CaseResult {
                name: "fast".into(),
                latency_ms: 1.0,
                success: true,
                tokens: 15,
                fps: None,
                drop_rate: None,
            })
        })));
        let current = r2.run("core", &BenchmarkConfig::default()).unwrap();
        r.set_baseline("core", baseline.clone());
        r.results.write().insert("core".into(), current);
        let c = r.compare("core").unwrap();
        assert!(
            c.regressions
                .iter()
                .any(|x| x.metric == "tokens" && x.violated),
            "token 上升 50% 必须触发回归"
        );
    }

    #[test]
    fn detects_latency_regression() {
        let r = runner_with_suite();
        let mut baseline = r.run("core", &BenchmarkConfig::default()).unwrap();
        baseline.p95_latency_ms = 10.0;
        r.set_baseline("core", baseline);
        let mut current = r.run("core", &BenchmarkConfig::default()).unwrap();
        current.p95_latency_ms = 20.0;
        r.results.write().insert("core".into(), current);
        let c = r.compare("core").unwrap();
        assert!(!c.passed);
        assert!(c.regressions[0].violated);
    }

    #[test]
    fn motion_gate() {
        let r = BenchmarkRunner::new();
        r.register(Suite::new("motion").add(FnCase::new("particles", |_| {
            Ok(CaseResult {
                name: "particles".into(),
                latency_ms: 5.0,
                success: true,
                tokens: 0,
                fps: Some(50.0),
                drop_rate: Some(0.08),
            })
        })));
        let result = r.run("motion", &BenchmarkConfig::default()).unwrap();
        r.set_baseline("motion", result);
        let c = r.compare("motion").unwrap();
        assert!(!c.passed);
    }
}
