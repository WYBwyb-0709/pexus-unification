/-!
# Registry 事务模型形式化

不变量：事务要么整体提交（epoch +1），要么整体回滚（epoch 与状态均不变）。
-/

namespace Pexus

structure Genome where
  id : String
  version : String
  allowed : Bool
  deriving DecidableEq, Repr

structure RegistryState where
  plugins : List Genome
  epoch : Nat
  deriving DecidableEq, Repr

def findPlugin (s : RegistryState) (id : String) : Option Genome :=
  s.plugins.find? (fun g => g.id == id)

def applyOp (s : RegistryState) : (String × Bool) → RegistryState
  | (id, true) =>
    if findPlugin s id |>.isSome then s
    else { s with plugins := ⟨id, "0.1.0", true⟩ :: s.plugins }
  | (id, false) =>
    { s with plugins := s.plugins.filter (fun g => g.id != id) }

def isConflict (s : RegistryState) (op : String × Bool) : Bool :=
  op.2 && (findPlugin s op.1).isSome

/-! 逐步应用；任一步冲突返回 none 表示整体回滚。 -/
def applyOps (s : RegistryState) : List (String × Bool) → Option RegistryState
  | [] => some s
  | op :: rest =>
    if isConflict s op then none
    else applyOps (applyOp s op) rest

def commit (s : RegistryState) (ops : List (String × Bool)) : RegistryState :=
  match applyOps s ops with
  | some next => if ops.isEmpty then s else { next with epoch := s.epoch + 1 }
  | none => s

theorem commit_success_bumps_epoch (s : RegistryState) (id : String) :
    (findPlugin s id).isNone →
    (commit s [(id, true)]).epoch = s.epoch + 1 := by
  intro h
  cases hf : findPlugin s id with
  | none => simp [commit, applyOps, isConflict, hf]
  | some _ => simp [hf] at h

theorem commit_conflict_rolls_back (s : RegistryState) (id : String) :
    (findPlugin s id).isSome → commit s [(id, true)] = s := by
  intro h
  simp [commit, applyOps, isConflict, h]

theorem commit_preserves_on_empty (s : RegistryState) : commit s [] = s := by
  simp [commit, applyOps]

/-! 原子性：首步冲突时，后续步骤不得产生任何副作用。 -/
theorem commit_atomic (s : RegistryState) (id : String) :
    (findPlugin s id).isSome →
    commit s [(id, true), ("other", false)] = s := by
  intro h
  simp [commit, applyOps, isConflict, h]

end Pexus
