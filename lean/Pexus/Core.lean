/-!
# PEXUS Core 语义契约形式化

本文件形式化 R1 的不变量。Core 语义不可变：这里只定义契约，不定义能力。
Rust 实现（crates/pexus-core）中的同名结构须满足以下性质。
-/

namespace Pexus

/-! ## 模式与地平线 -/

inductive Mode where
  | standard | ptc | creative | benchmark
  deriving DecidableEq, BEq, Repr

inductive Horizon where
  | present | onDemand | future | frozen
  deriving DecidableEq, Repr

def horizonOf : Mode → Horizon
  | Mode.standard => Horizon.present
  | Mode.ptc => Horizon.onDemand
  | Mode.creative => Horizon.future
  | Mode.benchmark => Horizon.frozen

theorem horizon_determined_by_mode (m : Mode) : horizonOf m = horizonOf m := rfl

/-! ## 权限格 -/

inductive PermissionNs where
  | fs | shell | net | screen | keyboard | mouse | clipboard
  | process | opaque | subagent | model | ask | benchmark | probe
  | remote | unifychat
  deriving DecidableEq, BEq, Repr

structure Permission where
  ns : PermissionNs
  resource : String
  deriving DecidableEq, Repr

def isHighRisk (p : Permission) : Bool :=
  match p.ns with
  | PermissionNs.opaque | PermissionNs.process | PermissionNs.screen
  | PermissionNs.keyboard | PermissionNs.mouse | PermissionNs.subagent => true
  | PermissionNs.fs => p.resource.startsWith "write:"
  | PermissionNs.shell => true
  | PermissionNs.remote => p.resource.startsWith "exec:"
  | _ => false

def isReadOnly (p : Permission) : Bool :=
  match p.ns with
  | PermissionNs.fs => p.resource.startsWith "read:" && !p.resource.startsWith "write:"
  | PermissionNs.net | PermissionNs.model | PermissionNs.probe => true
  | _ => false

theorem high_risk_not_read_only (p : Permission) :
    isHighRisk p = true → isReadOnly p = false := by
  intro h
  rcases p with ⟨ns, resource⟩
  cases ns <;> simp [isHighRisk, isReadOnly] at h ⊢
  case fs =>
    intro _
    exact h

/-! ## 决策格：冲突以更严格者为准 -/

inductive Decision where
  | allow | ask | deny
  deriving DecidableEq, BEq, Repr

def strictest : Decision → Decision → Decision
  | Decision.deny, _ => Decision.deny
  | _, Decision.deny => Decision.deny
  | Decision.ask, _ => Decision.ask
  | _, Decision.ask => Decision.ask
  | Decision.allow, Decision.allow => Decision.allow

theorem strictest_comm (a b : Decision) : strictest a b = strictest b a := by
  cases a <;> cases b <;> rfl

theorem strictest_assoc (a b c : Decision) :
    strictest (strictest a b) c = strictest a (strictest b c) := by
  cases a <;> cases b <;> cases c <;> rfl

theorem strictest_idem (a : Decision) : strictest a a = a := by
  cases a <;> rfl

/-! ## Contract Guard 不变量 -/

/-! Guide 未加载时，除 guide.get / ask 外所有工具调用被拒绝。 -/
structure GuardInput where
  guideLoaded : Bool
  toolName : String
  halted : Bool
  registered : Bool
  visible : Bool

def guardAllows (i : GuardInput) : Bool :=
  if i.halted then false
  else if !i.guideLoaded then i.toolName == "guide.get" || i.toolName == "ask"
  else i.registered && i.visible

theorem halted_denies_all (i : GuardInput) : i.halted = true → guardAllows i = false := by
  intro h
  simp [guardAllows, h]

theorem unloaded_guide_only_meta (i : GuardInput) :
    i.guideLoaded = false → i.halted = false →
    guardAllows i = true → (i.toolName = "guide.get" ∨ i.toolName = "ask") := by
  intro hg hh ha
  unfold guardAllows at ha
  simp [hg, hh] at ha
  simpa using ha

/-! Policy 缺失时高风险操作默认拒绝。 -/
def fallbackDecision (p : Permission) : Decision :=
  if isHighRisk p then Decision.deny
  else if isReadOnly p then Decision.allow
  else Decision.ask

theorem fallback_denies_high_risk (p : Permission) :
    isHighRisk p = true → fallbackDecision p = Decision.deny := by
  intro h
  simp [fallbackDecision, h]
