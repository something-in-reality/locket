import Locket.Code.Translated

/-!
# `switch::next`

`next` is the translation of the function in `crates/protocol/src/switch.rs`.
-/

namespace Locket.Switch

open Aeneas.Std Result
open locket.switch

deriving instance DecidableEq for Step, Activity, Running, Entry, Machine, Outcome, Action

/-- The machine after a step that succeeds. -/
def after (machine : Machine) : Step → Machine
  | .Copy => { machine with entry := .Stored }
  | .Boot => { machine with entry := .Next, tried := some .Boot }
  | .Switch => { machine with running := .Wanted, tried := some .Switch }
  | .Reboot => { machine with running := .Wanted }

/-- The machine after a step that has ended, and has succeeded only if `works`. A copy and a reboot are repeated until then. -/
def ended (machine : Machine) (step : Step) (works : Bool) : Machine :=
  if works ∨ step = .Copy ∨ step = .Reboot then after machine step else { machine with tried := some step }

/-- What `next` returns, by `next_eq`. -/
def action (machine : Machine) : Action := match (next machine).match with | .ok action => action | _ => .Wait

/-- The machine after at most as many steps as `works` has elements, each decided by `next`. -/
def follow (machine : Machine) : List Bool → Machine
  | [] => machine
  | works :: rest =>
    match action machine with
    | .Do step => follow (ended machine step works) rest
    | _ => machine

/-- What a machine comes to if every step succeeds. -/
def goal (machine : Machine) : Outcome :=
  match machine.entry, machine.running, machine.activity with
  | .Failed, _, _ => .CameBack
  | _, .NeedsReboot, .InUse => .Pending
  | _, _, _ => .Switched

theorem once_eq (machine : Machine) (step : Step) :
    once machine step = ok (if machine.tried = some step then .End .Failed else .Do step) := by
  obtain ⟨_, _, _, tried⟩ := machine
  rcases tried with _ | tried <;> try cases tried
  all_goals cases step <;> simp [once, locket.core.option.Option.Insts.CoreCmpPartialEqOption.eq, Step.Insts.CoreCmpPartialEqStep.eq, Step.read_discriminant]

/-- Proves a statement about each machine by its evaluation. -/
macro "each " machine:ident : tactic => `(tactic| (
  obtain ⟨entry, running, activity, tried⟩ := $machine
  cases entry <;> cases running <;> cases activity <;> rcases tried with _ | tried <;> try cases tried
  all_goals simp_all [action, next, once_eq, follow, ended, after, goal]))

/-- `next` returns an action: it neither panics nor runs forever. -/
theorem next_eq (machine : Machine) : next machine = ok (action machine) := by
  each machine

/-- If every step succeeds, a host comes to its outcome in at most three steps. -/
theorem next_ends (machine : Machine) (idle : machine.activity ≠ .Switching) (new : machine.tried = none) :
    action (follow machine [true, true, true]) = .End (goal machine) := by
  each machine

/-- Whatever was tried, and whether or not `Boot` and `Switch` have an effect, a host comes to an outcome in at most three
steps. -/
theorem next_ends_always (machine : Machine) (idle : machine.activity ≠ .Switching) (a b c : Bool) :
    ∃ outcome, action (follow machine [a, b, c]) = .End outcome := by
  cases a <;> cases b <;> cases c <;> each machine

/-- The outcome is `Switched` exactly if the wanted system runs and the next boot starts it. -/
theorem next_switched (machine : Machine) : action machine = .End .Switched ↔
    machine.entry = .Next ∧ machine.running = .Wanted ∧ machine.activity ≠ .Switching := by
  each machine

/-- `Boot` and `Switch` are not repeated. -/
theorem next_once (machine : Machine) (step : Step) (repeated : step = .Boot ∨ step = .Switch)
    (tried : machine.tried = some step) : action machine ≠ .Do step := by
  rcases repeated with rfl | rfl <;> each machine

/-- A host reboots only into the wanted system, and only while nobody is logged in and no switch is running. -/
theorem next_reboot (machine : Machine) (reboot : action machine = .Do .Reboot) :
    machine.activity = .Idle ∧ machine.entry = .Next := by
  each machine

/-- While a switch is running, a host does nothing. -/
theorem next_waits (machine : Machine) (switching : machine.activity = .Switching) : action machine = .Wait := by
  each machine

/-! ## Examples -/

/-- A host without the system copies it, makes it the next one, and reboots into it. -/
example : follow ⟨.Missing, .NeedsReboot, .Idle, none⟩ [true, true, true] = ⟨.Next, .Wanted, .Idle, some .Boot⟩ ∧
    action (follow ⟨.Missing, .NeedsReboot, .Idle, none⟩ [true, true, true]) = .End .Switched := by
  simp [action, next, once_eq, follow, ended, after]

/-- If `Boot` has no effect, the host has failed. -/
example : action (follow ⟨.Missing, .NeedsReboot, .Idle, none⟩ [true, false, true]) = .End .Failed := by
  simp [action, next, once_eq, follow, ended, after]

/-- A reboot is repeated, whatever was tried. -/
example (tried : Option Step) : action ⟨.Next, .NeedsReboot, .Idle, tried⟩ = .Do .Reboot := by
  simp [action, next]

end Locket.Switch
