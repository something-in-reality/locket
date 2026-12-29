import Locket.Code.Switch
import Locket.Examples

/-! The main theorems, each with the axioms that its proof uses. Only those of Lean itself are permitted. -/

open Lean Locket in
run_cmd
  for theorem_ in [
      ``Switch.next_eq, ``Switch.next_ends, ``Switch.next_ends_always, ``Switch.next_switched, ``Switch.next_once,
      ``Switch.next_reboot, ``Switch.next_waits] do
    let axioms ← collectAxioms theorem_
    logInfo m!"{theorem_}: {axioms}"
    unless axioms.all [``propext, ``Classical.choice, ``Quot.sound].contains do
      throwError "{theorem_} uses another axiom"
