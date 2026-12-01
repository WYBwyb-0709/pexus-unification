//! # pexus-subagent
//!
//! 受控并行的 Subagent Manager（§2.7 / §12）。权限子集不可提权；
//! 模型受白名单约束；预算、深度、并发、隔离均强制检查。

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use pexus_types::agent::{Budget, Isolation, SubagentHandle, SubagentSpec, SubagentState, Usage};
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::{new_id, now_rfc3339, Permission, PexusError, Result};

/// [v0.13.0 High] 终态 handle 数量上限：完成的 subagent 记录（含 result）
/// 此前永不回收，长时间运行会无界增长。超限淘汰最早创建的终态记录，
/// 运行中/Spawning 的 handle 永不淘汰。
const MAX_TERMINAL_HANDLES: usize = 1000;

/// 子 agent 执行器。Runtime 可替换为真实模型调用；默认是本地回显。
pub trait SubagentExecutor: Send + Sync {
    fn execute(&self, spec: &SubagentSpec, ctx: &CausationContext) -> Result<serde_json::Value>;
}

/// 默认执行器：返回任务摘要（不调用模型）。
pub struct EchoExecutor;
impl SubagentExecutor for EchoExecutor {
    fn execute(&self, spec: &SubagentSpec, _: &CausationContext) -> Result<serde_json::Value> {
        Ok(serde_json::json!({
            "task": spec.task,
            "summary": format!("subagent 完成: {}", spec.task),
        }))
    }
}

/// Manager 配置。
#[derive(Debug, Clone)]
pub struct ManagerConfig {
    pub max_depth: u32,
    pub max_concurrent: usize,
    pub model_whitelist: Vec<String>,
    pub allowed_isolation: Vec<Isolation>,
}

impl Default for ManagerConfig {
    fn default() -> Self {
        Self {
            max_depth: 2,
            max_concurrent: 4,
            model_whitelist: Vec::new(), // 空表示允许任意模型
            allowed_isolation: vec![Isolation::Process, Isolation::Container],
        }
    }
}

/// Subagent Manager。
pub struct SubagentManager {
    config: ManagerConfig,
    handles: RwLock<std::collections::BTreeMap<String, SubagentHandle>>,
    executor: Arc<dyn SubagentExecutor>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
}

impl SubagentManager {
    pub fn new(config: ManagerConfig) -> Self {
        Self {
            config,
            handles: RwLock::new(std::collections::BTreeMap::new()),
            executor: Arc::new(EchoExecutor),
            event_sink: RwLock::new(None),
        }
    }

    pub fn with_executor(mut self, executor: Arc<dyn SubagentExecutor>) -> Self {
        self.executor = executor;
        self
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    fn emit(&self, event_type: EventType, ctx: &CausationContext, payload: serde_json::Value) {
        if let Some(sink) = self.event_sink.read().clone() {
            let event =
                RawEvent::new(event_type, &ctx.session, &ctx.correlation_id, payload).inherit(ctx);
            sink(event);
        }
    }

    /// 派生子 agent。parent_permissions 为父 agent 的完整权限集合。
    pub fn spawn(
        &self,
        spec: SubagentSpec,
        parent_ctx: &CausationContext,
        parent_permissions: &[Permission],
    ) -> Result<SubagentHandle> {
        spec.validate_subset(parent_permissions)?;
        if spec.depth > self.config.max_depth {
            return Err(PexusError::Permission(format!(
                "超过最大深度 {}",
                self.config.max_depth
            )));
        }
        if let Some(model) = &spec.model {
            if !self.config.model_whitelist.is_empty()
                && !self.config.model_whitelist.contains(model)
            {
                return Err(PexusError::Permission(format!("模型不在白名单: {model}")));
            }
        }
        if !self.config.allowed_isolation.contains(&spec.isolation) {
            return Err(PexusError::Permission(format!(
                "隔离级别不允许: {:?}",
                spec.isolation
            )));
        }

        let id = new_id();
        let child_ctx = CausationContext {
            correlation_id: parent_ctx.correlation_id.clone(),
            causation_id: new_id(),
            session: parent_ctx.session.clone(),
            mode: parent_ctx.mode,
            agent_id: id.clone(),
            plugin: parent_ctx.plugin.clone(),
            remote_host: parent_ctx.remote_host.clone(),
            remote_span: parent_ctx.remote_span,
        };
        let handle = SubagentHandle {
            id: id.clone(),
            session: child_ctx.session.clone(),
            state: SubagentState::Spawning,
            depth: spec.depth,
            isolation: spec.isolation,
            model: spec.model.clone(),
            tools: spec.tools.clone().unwrap_or_default(),
            usage: Usage::default(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
            result: None,
            error: None,
        };
        // 并发上限检查与插入在同一写临界区完成，消除 TOCTOU：
        // 原实现先 read 计数、再 write 插入，两个并发 spawn 可同时通过检查。[第三轮独立审查]
        {
            let mut handles = self.handles.write();
            let running = handles
                .values()
                .filter(|h| matches!(h.state, SubagentState::Spawning | SubagentState::Running))
                .count();
            if running >= self.config.max_concurrent {
                return Err(PexusError::Budget(format!(
                    "超过并发上限 {}",
                    self.config.max_concurrent
                )));
            }
            handles.insert(id.clone(), handle.clone());
            // [v0.13.0] 终态记录有界化：按 created_at_ms 淘汰最早的终态 handle，
            // 保证 list() 不会随运行时间线性增长。运行中记录永不淘汰。
            if handles.len() > MAX_TERMINAL_HANDLES {
                let overflow = handles.len() - MAX_TERMINAL_HANDLES;
                let mut terminal: Vec<(i64, String)> = handles
                    .iter()
                    .filter(|(_, h)| {
                        !matches!(h.state, SubagentState::Spawning | SubagentState::Running)
                    })
                    .map(|(k, h)| (h.created_at_ms, k.clone()))
                    .collect();
                terminal.sort_unstable();
                for (_, key) in terminal.into_iter().take(overflow) {
                    handles.remove(&key);
                }
            }
        }
        self.emit(
            EventType::SubagentSpawn,
            &child_ctx,
            serde_json::json!({
                "subagent_id": id,
                "task": spec.task,
                "depth": spec.depth,
                "isolation": spec.isolation,
                "parent_causation": parent_ctx.causation_id,
            }),
        );

        // 执行前推进状态机 Spawning → Running（原实现从未进入 Running，wait/send
        // 的"运行中"分支形同虚设）。[第三轮独立审查]
        if let Some(h) = self.handles.write().get_mut(&id) {
            h.state = SubagentState::Running;
        }
        // 执行（同步；生产可替换为异步调度）。
        let started = Instant::now();
        let result = self.executor.execute(&spec, &child_ctx);
        let usage = Usage {
            wall_clock_ms: started.elapsed().as_millis() as u64,
            tool_calls: 0,
            tokens: 0,
            cost_usd: 0.0,
        };
        // 同步执行下 executor 已完成，副作用可能已经发生。超时/超预算时如实记录
        // usage 与已产生的结果/错误，再标记取消，避免账本与 handle 丢失信息。[第三轮独立审查]
        let over_reason = if let Some(max) = spec.deadline_ms {
            if usage.wall_clock_ms > max {
                Some("超过期限".to_string())
            } else {
                None
            }
        } else {
            None
        }
        .or_else(|| spec.budget.exceeded(&usage));
        if let Some(reason) = over_reason {
            if let Some(h) = self.handles.write().get_mut(&id) {
                h.usage = usage;
                match &result {
                    Ok(v) => h.result = Some(v.clone()),
                    Err(e) => h.error = Some(e.to_string()),
                }
            }
            return self.cancel_internal(&id, &child_ctx, &reason);
        }
        // [v0.11.0 Medium] executor 阻塞执行期间另一线程可能已 cancel(id)/send，
        // 旧实现无条件写 Completed/Failed 并覆盖 result/usage，导致已取消的子 agent
        // 被误报成功。现仅当仍处于 Running/Spawning 时才落终态；Cancelled 保留取消态。
        let emit_payload = {
            let mut h = self.handles.write();
            let Some(entry) = h.get_mut(&id) else {
                return Err(PexusError::NotFound(format!("子 agent 已移除: {id}")));
            };
            if !matches!(
                entry.state,
                SubagentState::Running | SubagentState::Spawning
            ) {
                // 已被 cancel 等改变状态：只记录 usage，不覆盖终态/结果。
                entry.usage = usage;
                None
            } else {
                match &result {
                    Ok(value) => {
                        entry.state = SubagentState::Completed;
                        entry.result = Some(value.clone());
                        entry.usage = usage;
                        Some(serde_json::json!({"subagent_id": id, "result": value}))
                    }
                    Err(e) => {
                        entry.state = SubagentState::Failed;
                        entry.error = Some(e.to_string());
                        entry.usage = usage;
                        Some(serde_json::json!({"subagent_id": id, "error": e.to_string()}))
                    }
                }
            }
        };
        if let Some(payload) = emit_payload {
            self.emit(EventType::SubagentResult, &child_ctx, payload);
        }
        self.handles
            .read()
            .get(&id)
            .cloned()
            .ok_or_else(|| PexusError::NotFound(format!("子 agent 已移除: {id}")))
    }

    fn cancel_internal(
        &self,
        id: &str,
        ctx: &CausationContext,
        reason: &str,
    ) -> Result<SubagentHandle> {
        let mut handles = self.handles.write();
        let h = handles
            .get_mut(id)
            .ok_or_else(|| PexusError::NotFound("subagent 不存在".into()))?;
        h.state = SubagentState::Cancelled;
        h.error = Some(reason.into());
        let out = h.clone();
        drop(handles);
        self.emit(
            EventType::SubagentCancel,
            ctx,
            serde_json::json!({"subagent_id": id, "reason": reason}),
        );
        Ok(out)
    }

    pub fn send(&self, handle: &str, message: &str) -> Result<()> {
        let mut handles = self.handles.write();
        let h = handles
            .get_mut(handle)
            .ok_or_else(|| PexusError::NotFound("subagent 不存在".into()))?;
        if h.state != SubagentState::Running && h.state != SubagentState::Spawning {
            return Err(PexusError::Conflict("subagent 已结束".into()));
        }
        h.result = Some(serde_json::json!({"message": message, "echoed_at": now_rfc3339()}));
        Ok(())
    }

    pub fn wait(&self, handle: &str, timeout: Option<Duration>) -> Result<SubagentHandle> {
        let deadline = timeout.map(|d| Instant::now() + d);
        loop {
            let h = self
                .handles
                .read()
                .get(handle)
                .cloned()
                .ok_or_else(|| PexusError::NotFound("subagent 不存在".into()))?;
            if !matches!(h.state, SubagentState::Spawning | SubagentState::Running) {
                return Ok(h);
            }
            if let Some(d) = deadline {
                if Instant::now() >= d {
                    return Err(PexusError::Timeout("等待 subagent 超时".into()));
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn cancel(&self, handle: &str, reason: &str) -> Result<SubagentHandle> {
        let ctx = CausationContext::default();
        self.cancel_internal(handle, &ctx, reason)
    }

    pub fn list(&self) -> Vec<SubagentHandle> {
        self.handles.read().values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<SubagentHandle> {
        self.handles.read().get(id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_types::Mode;

    fn spec() -> SubagentSpec {
        let mut s = SubagentSpec::new("review code");
        s.depth = 1;
        s
    }

    #[test]
    fn spawn_and_complete() {
        let m = SubagentManager::new(ManagerConfig::default());
        let ctx = CausationContext::root("s", Mode::Standard);
        let h = m.spawn(spec(), &ctx, &[]).unwrap();
        assert_eq!(h.state, SubagentState::Completed);
        assert!(h.result.is_some());
        assert_eq!(m.list().len(), 1);
    }

    /// [v0.13.0 High] 终态 handle 永不回收：循环 spawn 完成上万次后
    /// handles 表线性增长（每个含 result）。必须有终态数量上限。
    #[test]
    fn terminal_handles_are_bounded() {
        let m = SubagentManager::new(ManagerConfig::default());
        let ctx = CausationContext::root("s", Mode::Standard);
        for _ in 0..(MAX_TERMINAL_HANDLES + 20) {
            m.spawn(spec(), &ctx, &[]).unwrap();
        }
        assert!(
            m.list().len() <= MAX_TERMINAL_HANDLES,
            "终态 handle 表必须有上限"
        );
    }

    #[test]
    fn rejects_privilege_escalation() {
        let m = SubagentManager::new(ManagerConfig::default());
        let mut s = spec();
        s.permissions.push(Permission::new("shell:rm").unwrap());
        assert!(m.spawn(s, &CausationContext::default(), &[]).is_err());
    }

    #[test]
    fn enforces_concurrency_and_depth() {
        let cfg = ManagerConfig {
            max_concurrent: 1,
            max_depth: 1,
            ..Default::default()
        };
        let m = SubagentManager::new(cfg);
        // EchoExecutor 立即完成，并发槽随即释放；改为验证深度限制。
        let mut s = spec();
        s.depth = 2;
        assert!(m.spawn(s, &CausationContext::default(), &[]).is_err());
    }

    #[test]
    fn model_whitelist() {
        let cfg = ManagerConfig {
            model_whitelist: vec!["local:qwen".into()],
            ..Default::default()
        };
        let m = SubagentManager::new(cfg);
        let mut s = spec();
        s.model = Some("evil:model".into());
        assert!(m.spawn(s, &CausationContext::default(), &[]).is_err());
    }

    struct BlockingExecutor {
        started: Arc<std::sync::atomic::AtomicBool>,
        release: Arc<parking_lot::Condvar>,
        gate: Arc<parking_lot::Mutex<bool>>,
    }
    impl SubagentExecutor for BlockingExecutor {
        fn execute(&self, _: &SubagentSpec, _: &CausationContext) -> Result<serde_json::Value> {
            self.started
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let mut done = self.gate.lock();
            while !*done {
                self.release.wait(&mut done);
            }
            Ok(serde_json::json!({"ok": true}))
        }
    }

    #[test]
    fn state_passes_through_running_and_concurrency_is_enforced() {
        // 第三轮独立审查：执行期间状态应为 Running；并发上限在写入侧原子生效。
        use std::sync::atomic::AtomicBool;
        let started = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(parking_lot::Mutex::new(false));
        let release = Arc::new(parking_lot::Condvar::new());
        let exec = Arc::new(BlockingExecutor {
            started: started.clone(),
            gate: gate.clone(),
            release: release.clone(),
        });
        let cfg = ManagerConfig {
            max_concurrent: 1,
            ..Default::default()
        };
        let m = Arc::new(SubagentManager::new(cfg).with_executor(exec));
        let m2 = m.clone();
        let spawned = std::thread::spawn(move || {
            m2.spawn(spec(), &CausationContext::default(), &[]).unwrap()
        });
        // 等执行器进入阻塞点
        for _ in 0..200 {
            if started.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // 此时第一个 handle 应处于 Running，第二个 spawn 应被并发上限拒绝。
        let running_state = m.list().first().map(|h| h.state.clone());
        assert_eq!(running_state, Some(SubagentState::Running));
        assert!(m.spawn(spec(), &CausationContext::default(), &[]).is_err());
        // 放行第一个
        *gate.lock() = true;
        release.notify_all();
        let h = spawned.join().unwrap();
        assert_eq!(h.state, SubagentState::Completed);
    }
}
