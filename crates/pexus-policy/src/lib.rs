//! # pexus-policy
//!
//! 可替换的 Policy 引擎（§9.4）。Core 只依赖 trait；本实现可替换但不可绕过。
//! 冲突以更严格者为准，不可比较时默认拒绝。

use std::sync::Arc;

use parking_lot::RwLock;
use pexus_core::guard::PolicyEnforcer;
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::policy::{Decision, Permission};
use pexus_types::{new_id, PexusError, Result};

/// 策略评估结果。
#[derive(Debug, Clone)]
pub struct PolicyEvaluation {
    pub decision: Decision,
    pub matched_rule_ids: Vec<String>,
    pub default_applied: bool,
    pub reason: String,
}

/// 策略引擎。
pub struct PolicyEngine {
    rules: RwLock<Vec<pexus_types::policy::PolicyRule>>,
    /// 变更事件接收器（由 Runtime 提供，写 Ledger）。
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
}

impl Default for PolicyEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PolicyEngine {
    pub fn new() -> Self {
        Self {
            rules: RwLock::new(Vec::new()),
            event_sink: RwLock::new(None),
        }
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    fn emit_config_change(&self, action: &str, rule_id: &str) {
        if let Some(sink) = self.event_sink.read().clone() {
            sink(RawEvent::new(
                EventType::ConfigChange,
                "*",
                new_id(),
                serde_json::json!({"kind": "policy", "action": action, "rule_id": rule_id}),
            ));
        }
    }

    /// 添加或替换规则（同 id 覆盖），写 Ledger。
    pub fn set_rule(&self, rule: pexus_types::policy::PolicyRule) -> Result<()> {
        {
            let parts: Vec<&str> = rule.permission_pattern.split(':').collect();
            let heads = [
                "fs",
                "shell",
                "net",
                "screen",
                "keyboard",
                "mouse",
                "clipboard",
                "process",
                "opaque",
                "subagent",
                "model",
                "ask",
                "benchmark",
                "probe",
                "remote",
                "unifychat",
            ];
            if parts.len() < 2 || !heads.contains(&parts[0]) {
                return Err(PexusError::Config(format!(
                    "非法的权限模式: {}",
                    rule.permission_pattern
                )));
            }
        }
        let mut rules = self.rules.write();
        if let Some(pos) = rules.iter().position(|r| r.id == rule.id) {
            rules[pos] = rule.clone();
        } else {
            rules.push(rule.clone());
        }
        drop(rules);
        self.emit_config_change("set", &rule.id);
        Ok(())
    }

    pub fn revoke(&self, id: &str) -> Result<()> {
        let mut rules = self.rules.write();
        let before = rules.len();
        rules.retain(|r| r.id != id);
        if rules.len() == before {
            return Err(PexusError::NotFound(format!("策略不存在: {id}")));
        }
        drop(rules);
        self.emit_config_change("revoke", id);
        Ok(())
    }

    pub fn edit(
        &self,
        id: &str,
        mutate: impl FnOnce(&mut pexus_types::policy::PolicyRule),
    ) -> Result<()> {
        let mut rules = self.rules.write();
        let rule = rules
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| PexusError::NotFound(format!("策略不存在: {id}")))?;
        mutate(rule);
        let rid = rule.id.clone();
        drop(rules);
        self.emit_config_change("edit", &rid);
        Ok(())
    }

    pub fn list(&self) -> Vec<pexus_types::policy::PolicyRule> {
        self.rules.read().clone()
    }

    /// 完整评估（供 CLI/UI 展示）。
    pub fn evaluate(&self, permission: &Permission, ctx: &CausationContext) -> PolicyEvaluation {
        let mut decision = Decision::Allow;
        let mut matched = Vec::new();
        let mut found = false;
        for rule in self.rules.read().iter() {
            if rule.matches(
                permission.as_str(),
                ctx.plugin.as_deref(),
                ctx.mode,
                &ctx.session,
            ) {
                found = true;
                matched.push(rule.id.clone());
                decision = decision.strictest(rule.decision);
            }
        }
        if !found {
            // 无显式规则：高风险拒绝；只读允许；其余询问。
            decision = if permission.is_high_risk() {
                Decision::Deny
            } else if permission.is_read_only() {
                Decision::Allow
            } else {
                Decision::Ask
            };
            PolicyEvaluation {
                decision,
                matched_rule_ids: matched,
                default_applied: true,
                reason: "默认策略：高风险拒绝、只读允许、其余询问".into(),
            }
        } else {
            let reason = format!("匹配 {} 条规则，取更严格者", matched.len());
            PolicyEvaluation {
                decision,
                matched_rule_ids: matched,
                default_applied: false,
                reason,
            }
        }
    }
}

impl PolicyEnforcer for PolicyEngine {
    fn check(&self, permission: &Permission, ctx: &CausationContext) -> Decision {
        self.evaluate(permission, ctx).decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_types::Mode;

    fn rule(id: &str, pattern: &str, decision: Decision) -> pexus_types::policy::PolicyRule {
        pexus_types::policy::PolicyRule {
            id: id.into(),
            permission_pattern: pattern.into(),
            decision,
            plugin: None,
            mode: None,
            session: None,
            reason: "test".into(),
            permanent: true,
        }
    }

    #[test]
    fn default_policy() {
        let e = PolicyEngine::new();
        let ctx = CausationContext::root("s", Mode::Standard);
        assert_eq!(
            e.check(&Permission::new("fs:read:/w").unwrap(), &ctx),
            Decision::Allow
        );
        assert_eq!(
            e.check(&Permission::new("shell:rm").unwrap(), &ctx),
            Decision::Deny
        );
        assert_eq!(
            e.check(&Permission::new("ask:approve").unwrap(), &ctx),
            Decision::Ask
        );
        assert_eq!(
            e.check(&Permission::new("opaque:call").unwrap(), &ctx),
            Decision::Deny
        );
    }

    #[test]
    fn strictest_wins() {
        let e = PolicyEngine::new();
        e.set_rule(rule("r1", "fs:*", Decision::Allow)).unwrap();
        e.set_rule(rule("r2", "fs:write:*", Decision::Deny))
            .unwrap();
        let ctx = CausationContext::root("s", Mode::Standard);
        assert_eq!(
            e.check(&Permission::new("fs:write:/w").unwrap(), &ctx),
            Decision::Deny
        );
        assert_eq!(
            e.check(&Permission::new("fs:read:/w").unwrap(), &ctx),
            Decision::Allow
        );
    }

    #[test]
    fn scope_filters() {
        let e = PolicyEngine::new();
        let mut r = rule("r1", "ask:*", Decision::Deny);
        r.mode = Some(Mode::Ptc);
        e.set_rule(r).unwrap();
        let mut ctx = CausationContext::root("s", Mode::Standard);
        assert_eq!(
            e.check(&Permission::new("ask:approve").unwrap(), &ctx),
            Decision::Ask
        );
        ctx.mode = Mode::Ptc;
        assert_eq!(
            e.check(&Permission::new("ask:approve").unwrap(), &ctx),
            Decision::Deny
        );
    }

    #[test]
    fn revoke_and_edit() {
        let e = PolicyEngine::new();
        e.set_rule(rule("r1", "fs:*", Decision::Deny)).unwrap();
        assert_eq!(e.list().len(), 1);
        e.edit("r1", |r| r.decision = Decision::Allow).unwrap();
        assert_eq!(e.list()[0].decision, Decision::Allow);
        e.revoke("r1").unwrap();
        assert!(e.list().is_empty());
        assert!(e.revoke("r1").is_err());
    }
}
