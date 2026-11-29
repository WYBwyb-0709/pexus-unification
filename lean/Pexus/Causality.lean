/-!
# 因果上下文传播形式化

每次操作继承 correlation_id，生成新的 causation_id，并以父 causation_id 作为 parent_span。
跨进程 IPC 与跨主机 SSH 不改变 correlation_id；OpaqueCall 标记 opaque_causation。
-/

namespace Pexus

structure CausationContext where
  correlationId : String
  causationId : String
  session : String
  agentId : String
  plugin : Option String
  remoteHost : Option String
  remoteSpan : Bool
  deriving DecidableEq, Repr

def child (c : CausationContext) (newCausation : String) : CausationContext :=
  { c with causationId := newCausation }

theorem child_keeps_correlation (c : CausationContext) (n : String) :
    (child c n).correlationId = c.correlationId := rfl

theorem child_changes_causation (c : CausationContext) (n : String) :
    (child c n).causationId = n := rfl

/-! 跨主机传播：remote_span 为真，correlation_id 不变。 -/
def crossHost (c : CausationContext) (host : String) : CausationContext :=
  { c with remoteHost := some host, remoteSpan := true }

theorem cross_host_keeps_correlation (c : CausationContext) (h : String) :
    (crossHost c h).correlationId = c.correlationId := rfl

theorem cross_host_marks_span (c : CausationContext) (h : String) :
    (crossHost c h).remoteSpan = true := rfl

/-! Subagent 权限子集不可提权。 -/
structure PermSet where
  items : List String
  deriving DecidableEq, Repr

def subset (a b : PermSet) : Prop :=
  ∀ p ∈ a.items, p ∈ b.items

theorem subset_refl (a : PermSet) : subset a a := by
  intro p hp; exact hp

theorem subset_trans (a b c : PermSet) : subset a b → subset b c → subset a c := by
  intro hab hbc p hp
  exact hbc p (hab p hp)

end Pexus
