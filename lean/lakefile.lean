import Lake
open Lake DSL

package «pexus» where
  version := v!"0.1.0"

lean_lib Pexus where
  roots := #[`Pexus]

@[default_target]
lean_exe pexus_spec where
  root := `Pexus.Spec
