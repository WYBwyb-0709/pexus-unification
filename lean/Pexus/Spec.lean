import Pexus.Core
import Pexus.Registry
import Pexus.Policy
import Pexus.Ledger
import Pexus.Causality

/-!
# 汇总入口：Pexus Core 契约不变量集合

`lake env lean` 可检查本文件；所有不变量均来自 Core / Registry / Ledger / Causality / Policy。
-/


namespace Pexus.Spec

#check strictest_comm
#check strictest_assoc
#check fallback_denies_high_risk
#check halted_denies_all
#check commit_atomic
#check chain_valid_detects_break
#check rootSpan
#check child_keeps_correlation
#check cross_host_keeps_correlation
#check subset_trans
#check no_rules_high_risk_denied

end Pexus.Spec