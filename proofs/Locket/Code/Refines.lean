import Locket.Code.Read
import Locket.Code.Simulation

/-!
# The code refines the specification

`log.rs` has a history that the specification permits: `Correct` states what a reader, the caller of a batch and a process that
opens the log find in it.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (upto Keeps batchesOf lastOf)

variable {V : Type} {value : V → Value} {code : String → Component} {clone : core.clone.Clone V}

/-- Every state of the code is one of the protocol. -/
theorem simulates (clones : Clones clone) {t : State V} (reachable : Reachable value code clone t) :
    ∃ s layout, Protocol.Reachable code s ∧ Simulates value layout t s := by
  induction reachable with
  | start => exact ⟨_, fun _ => [], .start, simulates_start⟩
  | step t t' _ step ih =>
    obtain ⟨s, layout, reachable, sim⟩ := ih
    obtain ⟨s', layout', next, sim'⟩ :=
      simulates_step (Protocol.invariant reachable) (Protocol.reserved reachable) sim clones (Protocol.gap reachable) step
    rcases next with rfl | next
    · exact ⟨_, layout', reachable, sim'⟩
    · exact ⟨_, layout', .step _ _ reachable next, sim'⟩

variable (value code) in
/-- What a state of the code has of a history: pages of its events, positions of acknowledged batches, and files with its current
events, which `open` can read. -/
structure Correct (t : State V) (history : History) : Prop where
  valid : Valid code history
  pages : ∀ page ∈ t.pages, if page.isCurrent then Keeps (upto page.position history.log) page.log else
    page.log = (upto page.position history.log).filter (·.2 ∉ page.expired) ∧
      ∀ event ∈ history.log, event.2 ∈ page.expired → ¬ history.log.isCurrent event.1 event.2
  replies : ∀ reply ∈ t.replies, if reply.1.events = [] then reply.1.transaction.run code (upto reply.2.val history.log) = [] else
    ∃ position, position ≤ reply.2.val ∧ ⟨position, reply.1.transaction, reply.1.events⟩ ∈ history
  opens : ∀ files blobs result, t.IsRead files → log_rs.Log.open files blobs = ok result →
    ∃ log, result = .Ok log ∧ Keeps history.log (viewLog value log.events.val)

variable (value code clone) in
/-- The code refines the specification: a history belongs to each state, which is correct, and a step continues it or leaves it. -/
def Implements : Prop := ∃ R : State V → History → Prop, R {} [] ∧ ∀ t history, R t history → Correct value code t history ∧
  ∀ t', Step value code clone t t' → ∃ history', history <+: history' ∧ R t' history'

theorem Simulates.correct {t : State V} {s : Protocol.State} {layout : Layout V} (reachable : Protocol.Reachable code s) (sim : Simulates value layout t s) :
    Correct value code t s.history := by
  have inv := Protocol.invariant reachable
  have durable := Protocol.durable s reachable
  refine ⟨inv.valid, fun page member => durable.1 page (sim.pages ▸ member), fun reply member => ?_, fun map blobs result read opened => ?_⟩
  · obtain ⟨ordered, held, batch, position⟩ := sim.replies reply member
    rw [← batch]
    rcases durable.2 ordered held with there | ⟨empty, nothing⟩
    · have some' := ((Protocol.chain_bounds inv.chain).2 ordered there).2.2
      rw [ite_eq_right some'] at position ⊢
      exact ⟨ordered.position, position, List.mem_map.2 ⟨ordered, there, rfl⟩⟩
    · rw [ite_eq_left empty] at position ⊢
      rwa [position]
  · have separate := separate_ok inv (Protocol.reserved reachable) sim
    obtain ⟨c, complete, most, facts⟩ := open_ok (sim.stores.read read) separate rfl read.1 opened
    obtain ⟨before, writes, chain, last, keeps, isRead⟩ := inv.split complete most
    have ⟨facts, noError⟩ := facts writes isRead
    have noError := noError fun front w rest equal => by
      have := (inv.chain (before ++ front) w rest (by rw [chain, equal, List.append_assoc])).1.1
      rw [this]
      split
      · rename_i none; rw [none, List.append_nil, last]
      · rename_i some'; simp only [lastOf, List.getLast?_append_of_ne_nil _ some']
    cases result with
    | Err n => exact absurd rfl (noError n)
    | Ok log =>
      refine ⟨log, rfl, ?_⟩
      rw [(facts log rfl).1]
      exact (Protocol.readable s reachable).2 c writes isRead

theorem implements (clones : Clones clone) : Implements value code clone := by
  refine ⟨fun t history => ∃ s layout, Protocol.Reachable code s ∧ Simulates value layout t s ∧ s.history = history,
    ⟨{}, fun _ => [], .start, simulates_start, rfl⟩, ?_⟩
  rintro t _ ⟨s, layout, reachable, sim, rfl⟩
  refine ⟨sim.correct reachable, fun t' step => ?_⟩
  obtain ⟨s', layout', next, sim'⟩ :=
    simulates_step (Protocol.invariant reachable) (Protocol.reserved reachable) sim clones (Protocol.gap reachable) step
  rcases next with rfl | next
  · exact ⟨_, List.prefix_refl _, _, layout', reachable, sim', rfl⟩
  · exact ⟨_, (Protocol.refines s s' reachable next).2.1, _, layout', .step _ _ reachable next, sim', rfl⟩

end Locket.Code
