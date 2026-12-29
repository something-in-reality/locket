import Locket.Examples
import Locket.Refinement

/-!
# Example runs of the protocol

A deployment is sent to a process that another one replaces before the write is stored, and is sent again to the other one.
-/

namespace Locket.Protocol.Example

open Locket.Examples

instance (file : File) : Decidable file.isOpening := inferInstanceAs (Decidable (_ ∧ _))
instance (batch : Batch) (key : Key) : Decidable (batch.Conflicts key) :=
  inferInstanceAs (Decidable ((∃ read ∈ batch.reads, _) ∨ ∃ event ∈ batch.events, _))
instance (process : Process) (batch : Batch) (position : Nat) : Decidable (process.accepts batch position) :=
  inferInstanceAs (Decidable (∀ event ∈ process.log.events, _))

/-- A process that has opened the log. -/
def opened (files : List File) : Process := { files }
def opening (id name : Nat) : File := ⟨name, name, [], id⟩
def deployment : Batch :=
  ⟨1, 1, [["failed"], ["request"], ["command"]], .deploy one, [deployed one, start "mail" "order"], 1⟩

/-- Two processes open the log at the same time, after the first one has received the batch and has sent it to the storage. -/
def lost : File := ⟨2, 3, [⟨2, deployment⟩], 1⟩
def written : File := ⟨3, 4, [⟨3, deployment⟩], 2⟩

/-- Process 1 is replaced, and process 2 has stored and acknowledged the batch. -/
def final : State where
  files := [opening 1 1, opening 2 2, written]
  requests := [written, opening 2 2, lost, opening 1 1]
  pages := [⟨1, [], true⟩]
  batches := [deployment]
  replies := [⟨deployment, 3⟩]
  processes id := if id = 1 then some { files := [opening 1 1], pending := [⟨2, deployment⟩], write := some lost, isReplaced := true }
    else if id = 2 then some { files := [opening 1 1, opening 2 2, written] } else none

theorem computed : deployment.Computed code (· ∈ [⟨1, [], true⟩]) ⟨1, [], true⟩ (fun _ => none) := by
  refine ⟨by simp [deployment], fun _ _ => ⟨⟨1, [], true⟩, by simp, by simp [deployment],
    by simp [deployment], rfl⟩, ?_, ?_, ?_, by simp, ?_⟩
  · decide
  · intro _ _; rfl
  · simp [states, deployment]
  · simp [deployment]

/-- A state is equal to another one if its processes are. -/
theorem reachable_same {s s' : State} (h : Reachable code s) (same : { s with processes := s'.processes } = s')
    (processes : ∀ id, s.processes id = s'.processes id) : Reachable code s' := by
  rw [← same, ← funext processes]; exact h

example : Reachable code final := by
  have h := Reachable.step _ _ (.start (code := code)) (.opening 1 (opening 1 1) rfl rfl)
  have h := Reachable.step _ _ h (.store (opening 1 1) (.head _) (by nofun))
  have h := Reachable.step _ _ h (.created 1 _ (opening 1 1) rfl rfl (.head _))
  have h := Reachable.step _ _ h (.read 1 _ ⟨1, [], true⟩ rfl ⟨rfl, by nofun⟩ ⟨by decide, rfl, by nofun⟩ (by decide))
  have h := Reachable.step _ _ h (.compute deployment _ _ computed)
  have h := Reachable.step _ _ h (.append 1 _ deployment rfl ⟨rfl, by nofun⟩ (.inl (.head _)) (by decide) (by decide))
  have h := Reachable.step _ _ h (.write 1 _ 1 rfl ⟨rfl, by nofun⟩ rfl (by decide) (by nofun))
  have h := Reachable.step _ _ h (.opening 2 (opening 2 2) rfl rfl)
  have h := Reachable.step _ _ h (.store (opening 2 2) (.head _) (by decide))
  have h := Reachable.step _ _ h (.created 2 _ (opening 2 2) rfl rfl (.tail _ (.head _)))
  have h := Reachable.step _ _ h (.replaced 1 _ (opening 2 2) rfl (.tail _ (.head _)) rfl (.inr (by decide)))
  have h := Reachable.step _ _ h (.append 2 _ deployment rfl ⟨rfl, by nofun⟩ (.inl (.head _)) (by decide) (by decide))
  have h := Reachable.step _ _ h (.write 2 _ 1 rfl ⟨rfl, by nofun⟩ rfl (by decide) (by nofun))
  have h := Reachable.step _ _ h (.store written (.head _) (by decide))
  have h := Reachable.step _ _ h (.created 2 _ written rfl rfl (.tail _ (.tail _ (.head _))))
  have h := Reachable.step _ _ h (.reply 2 _ deployment 3 rfl ⟨rfl, by nofun⟩ (.inl (.head _)))
  refine reachable_same h rfl fun id => ?_
  by_cases one : id = 1
  · subst one; rfl
  · by_cases two : id = 2
    · subst two; rfl
    · simp [State.set, final, one, two]

/-! ## Reads from a replaced process

Two conditions of `Batch.Computed` and one of `Step.reply` compare positions. A caller needs them if it has read from a process
after another one has replaced it. -/

def order (id : String) : List Event := [set ["order", id] "apple", set ["stock", "apple"] "0"]
/-- Order 17 has the last apple. -/
def sold : Log := Examples.opened ++ [⟨4, .call "shop" (some "17"), order "17"⟩]
/-- The call for order 18 has read the configuration at position 5, and then the stock at position 3 of a replaced process. -/
def stale : Batch := ⟨2, 5, [["configuration"], ["stock", "apple"]], .call "shop" (some "18"), order "18", 5⟩

/-- Without `after ≤ position` for each read, the batch does not conflict, and the log becomes invalid. -/
theorem stale_read : Valid code sold ∧
    stale.events = stale.transaction.run (fun name input _ => code name input (Log.value Examples.opened)) sold ∧
    (∀ event ∈ sold.events, stale.after < event.2 → ¬ stale.Conflicts event.1.key) ∧
    ¬ Valid code (sold ++ [⟨6, stale.transaction, stale.events⟩]) := by
  decide

end Locket.Protocol.Example
