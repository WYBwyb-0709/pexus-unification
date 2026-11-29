//! Horizon Manager：模式状态机与能力地平线（§2.1 / §4.5）。

use parking_lot::RwLock;
use std::collections::BTreeMap;

use pexus_types::{Horizon, Mode, PexusError, Result, SessionId};

/// 模式切换请求。
#[derive(Debug, Clone)]
pub struct ModeSwitch {
    pub session: SessionId,
    pub from: Mode,
    pub to: Mode,
    pub explicit_confirm: bool,
}

/// 模式切换副作用提示（由 Core/上层执行）。
#[derive(Debug, Clone, Default)]
pub struct SwitchEffects {
    pub clear_ptc_expansion: bool,
    pub create_forge_branch: bool,
    pub destroy_unapproved_drafts: bool,
    pub keep_approved_plugins: bool,
    pub create_benchmark_branch: bool,
    pub destroy_shadow_env: bool,
    pub restore_previous_mode: Option<Mode>,
}

/// 会话模式状态。
#[derive(Debug, Clone)]
struct SessionMode {
    current: Mode,
    /// 进入基准测试前的模式，用于返回时恢复。
    benchmark_origin: Option<Mode>,
}

/// Horizon Manager 管理每个会话的模式与地平线。
#[derive(Default)]
pub struct HorizonManager {
    sessions: RwLock<BTreeMap<SessionId, SessionMode>>,
}

impl HorizonManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_or_init(&self, session: &str, default: Mode) -> Mode {
        let mut s = self.sessions.write();
        s.entry(session.to_string())
            .or_insert_with(|| SessionMode {
                current: default,
                benchmark_origin: None,
            })
            .current
    }

    pub fn mode(&self, session: &str) -> Mode {
        self.sessions
            .read()
            .get(session)
            .map(|s| s.current)
            .unwrap_or(Mode::Standard)
    }

    pub fn horizon(&self, session: &str) -> Horizon {
        Horizon::for_mode(self.mode(session))
    }

    /// 验证并执行模式切换，返回需要上层执行的副作用。
    ///
    /// 以会话中记录的真实模式为准，绝不信任调用方传入的 `from`：否则伪造起点可
    /// 绕过确认检查、跳过副作用（如逃离 Benchmark 销毁影子环境、绕过 Creative
    /// 销毁未批准草稿）。`from` 仅作为"调用方认为的当前模式"做一致性校验。
    pub fn switch(&self, req: ModeSwitch) -> Result<SwitchEffects> {
        // 全程持有 write lock：起点校验与状态写回在同一临界区，消除并发切换的
        // TOCTOU（两个线程都读到旧模式、都通过校验、互相覆盖）。
        let mut sessions = self.sessions.write();
        let current = sessions
            .get(&req.session)
            .map(|s| s.current)
            .unwrap_or(Mode::Standard);
        if req.from != current {
            return Err(PexusError::Contract(format!(
                "模式切换起点不一致: 调用方声明 {}, 会话实际 {}",
                req.from, current
            )));
        }
        if req.from == req.to {
            return Ok(SwitchEffects::default());
        }
        if req.to.requires_confirmation_to_enter() && !req.explicit_confirm {
            return Err(PexusError::Permission(format!(
                "进入 {} 模式需要显式确认",
                req.to
            )));
        }

        let mut effects = SwitchEffects::default();
        match (req.from, req.to) {
            (Mode::Standard, Mode::Ptc) | (Mode::Ptc, Mode::Standard) => {
                effects.clear_ptc_expansion = true;
            }
            (Mode::Standard | Mode::Ptc, Mode::Creative) => {
                effects.create_forge_branch = true;
            }
            (Mode::Creative, Mode::Standard | Mode::Ptc) => {
                effects.destroy_unapproved_drafts = true;
                effects.keep_approved_plugins = true;
            }
            (_, Mode::Benchmark) => {
                effects.create_benchmark_branch = true;
                effects.restore_previous_mode = Some(req.from);
            }
            (Mode::Benchmark, _) => {
                effects.destroy_shadow_env = true;
            }
            _ => {}
        }

        let state = sessions
            .entry(req.session.clone())
            .or_insert_with(|| SessionMode {
                current: req.from,
                benchmark_origin: None,
            });
        if req.to == Mode::Benchmark {
            state.benchmark_origin = Some(req.from);
        }
        if req.from == Mode::Benchmark {
            state.benchmark_origin = None;
        }
        state.current = req.to;
        Ok(effects)
    }

    /// 基准测试模式返回原模式。
    pub fn leave_benchmark(&self, session: &str) -> Result<Mode> {
        let mut sessions = self.sessions.write();
        let state = sessions
            .get_mut(session)
            .ok_or_else(|| PexusError::NotFound("会话不存在".into()))?;
        if state.current != Mode::Benchmark {
            return Err(PexusError::Contract("当前不在基准测试模式".into()));
        }
        let origin = state.benchmark_origin.take().unwrap_or(Mode::Standard);
        state.current = origin;
        Ok(origin)
    }

    pub fn remove_session(&self, session: &str) {
        self.sessions.write().remove(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_ptc_switch_clears_expansion() {
        let h = HorizonManager::new();
        h.get_or_init("s", Mode::Standard);
        let e = h
            .switch(ModeSwitch {
                session: "s".into(),
                from: Mode::Standard,
                to: Mode::Ptc,
                explicit_confirm: false,
            })
            .unwrap();
        assert!(e.clear_ptc_expansion);
        assert_eq!(h.mode("s"), Mode::Ptc);
        assert_eq!(h.horizon("s"), Horizon::OnDemand);
    }

    #[test]
    fn creative_requires_confirm() {
        let h = HorizonManager::new();
        h.get_or_init("s", Mode::Standard);
        assert!(h
            .switch(ModeSwitch {
                session: "s".into(),
                from: Mode::Standard,
                to: Mode::Creative,
                explicit_confirm: false
            })
            .is_err());
        let e = h
            .switch(ModeSwitch {
                session: "s".into(),
                from: Mode::Standard,
                to: Mode::Creative,
                explicit_confirm: true,
            })
            .unwrap();
        assert!(e.create_forge_branch);
    }

    #[test]
    fn benchmark_roundtrip() {
        let h = HorizonManager::new();
        h.get_or_init("s", Mode::Ptc);
        h.switch(ModeSwitch {
            session: "s".into(),
            from: Mode::Ptc,
            to: Mode::Benchmark,
            explicit_confirm: true,
        })
        .unwrap();
        assert_eq!(h.mode("s"), Mode::Benchmark);
        assert_eq!(h.leave_benchmark("s").unwrap(), Mode::Ptc);
        assert_eq!(h.mode("s"), Mode::Ptc);
    }

    #[test]
    fn forged_from_is_rejected() {
        // 第三轮独立审查：伪造起点不得绕过状态机/副作用。
        let h = HorizonManager::new();
        h.get_or_init("s", Mode::Standard);
        // 会话实际是 Standard，却声明从 Benchmark 出发切走 → 应拒绝。
        assert!(h
            .switch(ModeSwitch {
                session: "s".into(),
                from: Mode::Benchmark,
                to: Mode::Standard,
                explicit_confirm: true,
            })
            .is_err());
        assert_eq!(h.mode("s"), Mode::Standard);
    }

    #[test]
    fn creative_confirm_cannot_be_bypassed_by_forged_from() {
        // 即使伪造 from 也无法跳过进入 Creative 的显式确认。
        let h = HorizonManager::new();
        h.get_or_init("s", Mode::Standard);
        assert!(h
            .switch(ModeSwitch {
                session: "s".into(),
                from: Mode::Ptc, // 伪造
                to: Mode::Creative,
                explicit_confirm: false,
            })
            .is_err());
    }
}
