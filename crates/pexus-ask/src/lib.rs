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
    pub fn respond(
        &self,
        id: &str,
        answer: impl Into<String>,
        accepted: bool,
        decided_by: &str,
    ) -> Result<AskResponse> {
        let answer = answer.into();
        let resp = AskResponse {
            id: id.to_string(),
            answer,
            accepted,
            timed_out: false,
            at_ms: chrono::Utc::now().timestamp_millis(),
        };
        if let Some(tx) = self.responders.read().get(id) {
            let _ = tx.send(resp.clone());
        }
        self.responses.write().insert(id.to_string(), resp.clone());
        self.queue.write().remove(id);
        let ctx = CausationContext::default();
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

    ///  clears 已处理请求（保留响应记录）。
    pub fn clear_processed(&self) {
        self.queue.write().clear();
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
