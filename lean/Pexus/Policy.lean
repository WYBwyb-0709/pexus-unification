import Pexus.Core

/-!
# Policy 决策模型形式化

Policy 可替换但不可绕过；冲突以更严格者为准；缺失时默认拒绝高风险，仅允许只读白名单。
-/

namespace Pexus

/-! 规则作用域。 -/
structure Rule where
  id : String
  pattern : String
  decision : Decision
  plugin : Option String
  mode : Option Mode
  deriving DecidableEq, BEq, Repr

/-! 简化 glob：`*` 匹配任意串。 -/
def glob : String → String → Bool
  | "*", _ => true
  | p, s => p == s

def ruleMatches (r : Rule) (perm : String) (plugin : Option String) (m : Mode) : Bool :=
  glob r.pattern perm &&
  (r.plugin == none || r.plugin == plugin) &&
  (r.mode == none || r.mode == some m)

def evaluate (rules : List Rule) (perm : String) (plugin : Option String) (m : Mode)
    (isHigh : Bool) (isRead : Bool) : Decision :=
  let matched := rules.filter (fun r => ruleMatches r perm plugin m)
  if matched.isEmpty then
    if isHigh then Decision.deny else if isRead then Decision.allow else Decision.ask
  else
    matched.foldl (fun acc r => strictest acc r.decision) Decision.allow

theorem no_rules_high_risk_denied (perm : String) (m : Mode) :
    evaluate [] perm none m true false = Decision.deny := by
  simp [evaluate]

theorem no_rules_readonly_allowed (perm : String) (m : Mode) :
    evaluate [] perm none m false true = Decision.allow := by
  simp [evaluate]

theorem conflicting_rules_strictest (perm : String) (m : Mode) :
    evaluate [
      { id := "a", pattern := "*", decision := Decision.allow, plugin := none, mode := none },
      { id := "b", pattern := "*", decision := Decision.deny, plugin := none, mode := none }
    ] perm none m false false = Decision.deny := by
  simp [evaluate, ruleMatches, glob, strictest]

end Pexus
