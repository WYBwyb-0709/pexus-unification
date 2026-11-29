//! Core 内部事件总线。Core 不执行工具，但强制事件、注册与因果。

use parking_lot::RwLock;
use std::sync::Arc;

/// 总线事件：轻量、带因果字段。
#[derive(Debug, Clone)]
pub struct BusEvent {
    pub topic: String,
    pub payload: serde_json::Value,
    pub causation_id: String,
    pub correlation_id: String,
}

impl BusEvent {
    pub fn new(
        topic: impl Into<String>,
        payload: serde_json::Value,
        causation_id: &str,
        correlation_id: &str,
    ) -> Self {
        Self {
            topic: topic.into(),
            payload,
            causation_id: causation_id.into(),
            correlation_id: correlation_id.into(),
        }
    }
}

type Subscriber = Arc<dyn Fn(&BusEvent) + Send + Sync>;

/// 事件总线。订阅者按注册顺序同步调用；生产实现可替换为异步队列。
#[derive(Default)]
pub struct EventBus {
    subs: RwLock<Vec<(String, Subscriber)>>,
    log: RwLock<Vec<BusEvent>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe<F>(&self, topic: impl Into<String>, f: F)
    where
        F: Fn(&BusEvent) + Send + Sync + 'static,
    {
        self.subs.write().push((topic.into(), Arc::new(f)));
    }

    pub fn publish(&self, event: BusEvent) {
        // 先记录，再通知；通知中的 panic 不影响其他订阅者。
        self.log.write().push(event.clone());
        let subs = self.subs.read();
        for (t, s) in subs.iter() {
            if t == &event.topic || t == "*" {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s(&event)));
                if result.is_err() {
                    eprintln!("[pexus-core] subscriber panicked on topic {}", event.topic);
                }
            }
        }
    }

    pub fn history(&self) -> Vec<BusEvent> {
        self.log.read().clone()
    }

    pub fn clear_history(&self) {
        self.log.write().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn publish_and_subscribe() {
        let bus = EventBus::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        bus.subscribe("tool", move |_| {
            h.fetch_add(1, Ordering::SeqCst);
        });
        bus.publish(BusEvent::new("tool", serde_json::json!({}), "c", "r"));
        bus.publish(BusEvent::new("other", serde_json::json!({}), "c", "r"));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(bus.history().len(), 2);
    }
}
