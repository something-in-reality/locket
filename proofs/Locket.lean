import Locket.Code.AppReturns
import Locket.Code.Example
import Locket.Code.Switch
import Locket.Consequences
import Locket.Examples
import Locket.Host
import Locket.Run

/-! The main theorems, each with the axioms that its proof uses. Only those of Lean itself are permitted. -/

open Lean Locket in
run_cmd
  for theorem_ in [
      ``numbered, ``handled_increases, ``answered_once, ``request_kept, ``Protocol.refines, ``Protocol.readable, ``Protocol.durable,
      ``Code.implements, ``Code.current_ok, ``Code.following_ok, ``Code.state_keys, ``Code.prefixes_keys, ``Code.next_read, ``Code.next_call, ``Code.next_end,
      ``Code.pages_consistent, ``Code.isOk_app_next, ``Code.isOk_state, ``Code.isOk_prefixes,
      ``Code.log_returns, ``runs_signed, ``installs_increase, ``Switch.next_eq, ``Switch.next_ends, ``Switch.next_ends_always, ``Switch.next_switched,
      ``Switch.next_once, ``Switch.next_reboot, ``Switch.next_waits] do
    let axioms ← collectAxioms theorem_
    logInfo m!"{theorem_}: {axioms}"
    unless axioms.all [``propext, ``Classical.choice, ``Quot.sound].contains do
      throwError "{theorem_} uses another axiom"
