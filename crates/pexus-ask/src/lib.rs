//! # pexus-ask
//!
//! Ask 服务（§2.8 / §9.3）。五种 kind；超时默认 cancel，不得默认允许高风险操作；
//! approve 与 Policy 共用决策点；问答写入 Ledger；Shell/Tray/CLI/MCP 可响应。

use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use pexus_types::agent::{AskKind, AskRequest, AskResponse, QueuedAsk};
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::{PexusError, Result};

/// Ask 服务。
pub struct AskService {
    queue: RwLock<BTreeMap<String, QueuedAsk>>,
    responders: RwLock<BTreeMap<String, Sender<AskResponse>>>,
    responses: RwLock<BTreeMap<String, AskResponse>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
}

impl Default for AskService {
    fn default() -> Self {
        Self::new()
    }
}

impl AskService {
    pub fn new() -> Self {
        Self {
            queue: RwLock::new(BTreeMap::new()),
            responders: RwLock::new(BTreeMap::new()),
            responses: RwLock::new(BTreeMap::new()),
            event_sink: RwLock::new(None),
        }
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    fn emit(&self, event_type: EventType, ctx: &CausationContext, payload: serde_json::Value) {
        if let Some(sink) = self.event_sink.read().clone() {
            sink(
                RawEvent::new(event_type, &ctx.session, &ctx.correlation_id, payload).inherit(ctx),
            );
        }
    }

    /// 创建并排队一个 Ask 请求。
    pub fn enqueue(&self, req: AskRequest, priority: u8) -> Result<()> {
        if req.kind.is_high_risk_kind() && req.default.as_deref() == Some("allow") {
            return Err(PexusError::Policy("高风险 Ask 不得设置默认允许".into()));
        }
        self.queue.write().insert(
            req.id.clone(),
            QueuedAsk {
                request: req.clone(),
                priority,
                enqueued_at_ms: chrono::Utc::now().timestamp_millis(),
            },
        );
        self.emit(
            EventType::AskRequest,
            &CausationContext {
                correlation_id: req.correlation_id.clone(),
                causation_id: req.id.clone(),
                session: req.session.clone(),
                mode: pexus_types::Mode::Standard,
                agent_id: "main".into(),
                plugin: None,
                remote_host: None,
                remote_span: false,
            },
            serde_json::to_value(&req).unwrap_or_default(),
        );
        Ok(())
    }

    /// 阻塞等待响应（超时默认 cancel）。
    pub fn ask_blocking(&self, mut req: AskRequest, priority: u8) -> Result<AskResponse> {
        let (tx, rx): (Sender<AskResponse>, Receiver<AskResponse>) = channel();
        self.enqueue(req.clone(), priority)?;
        self.responders.write().insert(req.id.clone(), tx);
        let timeout = req
            .timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_secs(30));
        let result = rx.recv_timeout(timeout);
        self.responders.write().remove(&req.id);
        match result {
            Ok(resp) => Ok(resp),
            Err(_) => {
                req.default = None; // 超时不得默认允许
                let resp = AskResponse {
                    id: req.id.clone(),
                    answer: "cancel".into(),
                    accepted: false,
                    timed_out: true,
                    at_ms: chrono::Utc::now().timestamp_millis(),
                };
                self.responses.write().insert(req.id.clone(), resp.clone());
                self.queue.write().remove(&req.id);
                Ok(resp)
            }
        }
    }

    /// 从 Shell/Tray/CLI/MCP 提交响应。
    ///
    /// [v0.17.0 Medium] 必须针对**真实存在且尚未应答**的 Ask 提交：
    /// 旧实现接受任意 id 并覆盖已有记录 → 可把先前的 accepted:false 改写为 true
    /// （篡改审计结论），或对不存在的 id 注入审计事件。
    /// 响应事件的 CausationContext 也必须沿用请求的 correlation_id/session，
    /// 否则响应无法与请求在账本中关联（跨端审计断链）。
    pub fn respond(
        &self,
        id: &str,
        answer: impl Into<String>,
        accepted: bool,
        decided_by: &str,
    ) -> Result<AskResponse> {
        let answer = answer.into();
        // 必须能对应到待应答的请求。
        let Some(queued) = self.queue.read().get(id).cloned() else {
            return Err(PexusError::NotFound(format!(
                "未知或已关闭的 Ask 请求: {id}"
            )));
        };
        let resp = AskResponse {
            id: id.to_string(),
            answer,
            accepted,
            timed_out: false,
            at_ms: chrono::Utc::now().timestamp_millis(),
        };
        // 检查与写入在同一临界区，杜绝并发重复响应（后者覆盖前者结论）。
        {
            let mut responses = self.responses.write();
            if responses.contains_key(id) {
                return Err(PexusError::Conflict(format!(
                    "Ask 请求已存在响应，拒绝覆盖: {id}"
                )));
            }
            responses.insert(id.to_string(), resp.clone());
        }
        if let Some(tx) = self.responders.read().get(id) {
            let _ = tx.send(resp.clone());
        }
        self.queue.write().remove(id);
        // 沿用请求上下文，保持请求-响应在账本上可关联。
        let ctx = CausationContext {
            correlation_id: queued.request.correlation_id.clone(),
            causation_id: id.to_string(),
            session: queued.request.session.clone(),
            mode: pexus_types::Mode::Standard,
            agent_id: "main".into(),
            plugin: None,
            remote_host: None,
            remote_span: false,
        };
        self.emit(
            EventType::AskResponse,
            &ctx,
            serde_json::json!({
                "id": id,
                "answer": resp.answer,
                "accepted": resp.accepted,
                "decided_by": decided_by,
            }),
        );
        Ok(resp)
    }

    /// 非阻塞创建 Ask（由外部循环响应）。
    pub fn ask(&self, req: AskRequest, priority: u8) -> Result<()> {
        self.enqueue(req, priority)
    }

    pub fn pending(&self) -> Vec<QueuedAsk> {
        let mut items: Vec<QueuedAsk> = self.queue.read().values().cloned().collect();
        items.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then(a.enqueued_at_ms.cmp(&b.enqueued_at_ms))
        });
        items
    }

    pub fn response(&self, id: &str) -> Option<AskResponse> {
        self.responses.read().get(id).cloned()
    }

    /// 清除已处理的请求（保留响应记录）。
    ///
    /// [v0.17.0 Medium] 旧实现 `queue.clear()` 会把**尚未应答**的待处理 Ask
    /// 一并删除：正在 `ask_blocking` 等待的请求永远收不到响应（只能死等到超时），
    /// 未阻塞的 Ask 静默丢失且不产生任何事件。现在只移除已有响应记录的条目。
    pub fn clear_processed(&self) {
        let responses = self.responses.read();
        self.queue
            .write()
            .retain(|id, _| !responses.contains_key(id));
    }
}

/// 构造 approve 类型 Ask（与 Policy 共用决策点）。
pub fn approval_ask(
    question: impl Into<String>,
    session: &str,
    correlation_id: &str,
    risk_note: Option<String>,
) -> AskRequest {
    let mut req = AskRequest::new(question, AskKind::Approve, session, correlation_id);
    req.options = vec!["approve".into(), "deny".into()];
    req.risk_note = risk_note;
    req
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_risk_no_default_allow() {
        let s = AskService::new();
        let mut req = AskRequest::new("批准删除?", AskKind::Approve, "s", "c");
        req.default = Some("allow".into());
        assert!(s.enqueue(req, 1).is_err());
    }

    #[test]
    fn blocking_response() {
        let s = AskService::new();
        let svc = Arc::new(s);
        let req = AskRequest::new("继续?", AskKind::Confirm, "s", "c");
        let id = req.id.clone();
        let bg = svc.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            bg.respond(&id, "yes", true, "user").unwrap();
        });
        let resp = svc.ask_blocking(req, 1).unwrap();
        assert!(resp.accepted);
        assert!(!resp.timed_out);
        assert!(svc.pending().is_empty());
    }

    #[test]
    fn timeout_defaults_cancel() {
        let s = AskService::new();
        let mut req = AskRequest::new("继续?", AskKind::Confirm, "s", "c");
        req.timeout_ms = Some(30);
        let resp = s.ask_blocking(req, 1).unwrap();
        assert!(resp.timed_out);
        assert!(!resp.accepted);
        assert_eq!(resp.answer, "cancel");
    }

    #[test]
    fn priority_queue() {
        let s = AskService::new();
        let mut low = AskRequest::new("low", AskKind::Clarify, "s", "c");
        low.id = "low".into();
        let mut high = AskRequest::new("high", AskKind::Approve, "s", "c");
        high.id = "high".into();
        s.ask(low, 1).unwrap();
        s.ask(high, 9).unwrap();
        assert_eq!(s.pending()[0].request.id, "high");
    }
}

#[cfg(test)]
mod v017_tests {
    use super::*;

    /// [v0.17.0 Medium] clear_processed 不得丢弃尚未应答的 Ask：
    /// 旧实现 queue.clear() 让阻塞等待者永等，未阻塞请求静默丢失。
    #[test]
    fn clear_processed_keeps_pending_asks() {
        let s = AskService::new();
        let pending = AskRequest::new("仍在等待?", AskKind::Confirm, "s", "c");
        let pending_id = pending.id.clone();
        s.ask(pending, 1).unwrap();
        // 另一条已被应答。
        let mut answered = AskRequest::new("已答?", AskKind::Confirm, "s", "c");
        answered.id = "answered".into();
        s.ask(answered, 1).unwrap();
        s.respond("answered", "yes", true, "user").unwrap();

        s.clear_processed();
        assert!(
            s.pending().iter().any(|q| q.request.id == pending_id),
            "未应答的 Ask 不得被清除"
        );
        assert!(
            !s.pending().iter().any(|q| q.request.id == "answered"),
            "已应答的 Ask 应被清除"
        );
    }

    /// [v0.17.0 Medium] 不得覆盖已有响应（此前可把 accepted:false 改写为 true）。
    #[test]
    fn respond_cannot_overwrite_existing_decision() {
        let s = AskService::new();
        let mut req = AskRequest::new("批准?", AskKind::Approve, "s", "c");
        req.id = "a1".into();
        s.ask(req, 1).unwrap();
        s.respond("a1", "deny", false, "user").unwrap();
        assert!(
            s.respond("a1", "allow", true, "user").is_err(),
            "重复响应必须被拒绝（不得篡改既有结论）"
        );
        assert!(!s.response("a1").unwrap().accepted);
    }

    /// [v0.17.0 Medium] 不得对未知 id 注入响应/审计事件。
    #[test]
    fn respond_rejects_unknown_id() {
        let s = AskService::new();
        assert!(s.respond("does-not-exist", "allow", true, "user").is_err());
        assert!(s.response("does-not-exist").is_none());
    }

    /// [v0.17.0 Medium] 响应事件必须继承请求的 correlation_id/session。
    #[test]
    fn respond_event_inherits_request_context() {
        let s = AskService::new();
        let events = Arc::new(std::sync::Mutex::new(Vec::<RawEvent>::new()));
        let sink = events.clone();
        s.set_event_sink(Arc::new(move |e: RawEvent| {
            sink.lock().unwrap().push(e);
        }));
        let mut req = AskRequest::new("批准?", AskKind::Approve, "sess-9", "corr-9");
        req.id = "a2".into();
        s.ask(req, 1).unwrap();
        s.respond("a2", "allow", true, "user").unwrap();
        let evs = events.lock().unwrap();
        let resp_ev = evs
            .iter()
            .find(|e| matches!(e.event_type, EventType::AskResponse))
            .expect("必须产生 AskResponse 事件");
        assert_eq!(resp_ev.correlation_id, "corr-9");
        assert_eq!(resp_ev.session, "sess-9");
    }
}
