import Locket.Examples
import Locket.Refinement

/-!
# Example runs of the protocol

The first run has everything that the protocol permits. The other examples show for some rules what happens without them.
-/

namespace Locket.Protocol.Example

open Locket.Examples

instance (batch : Batch) (key : Key) : Decidable (batch.Conflicts key) :=
  inferInstanceAs (Decidable ((∃ read ∈ batch.reads, _) ∨ ∃ event ∈ batch.events, _))
instance (batch : Batch) (page : Page) : Decidable (batch.Uses page) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))
instance (process : Process) (batch : Batch) : Decidable (process.accepts batch) :=
  inferInstanceAs (Decidable (_ ∧ ∀ event ∈ process.events, _))

/-- It is enough to look at the keys that the log has. -/
theorem keeps_of {log kept : Log} (sub : kept.Sublist log) (all : ∀ key ∈ log.map (·.1.key),
    kept.findRev? (·.1.key = key) = log.findRev? (·.1.key = key) ∨ log.current key = none ∧ kept.findRev? (·.1.key = key) = none) :
    Keeps log kept := by
  refine ⟨sub, fun key => ?_⟩
  by_cases held : key ∈ log.map (·.1.key)
  · exact all key held
  · have none : ∀ list : Log, list.Sublist log → list.findRev? (·.1.key = key) = none := fun list sub => by
      rw [List.findRev?_eq_find?_reverse, List.find?_eq_none]
      intro event member same
      exact held (List.mem_map.2 ⟨event, sub.subset (List.mem_reverse.1 member), by simpa using same⟩)
    exact .inl ((none kept sub).trans (none log (List.Sublist.refl _)).symm)

/-- Without a compaction, a process reads every write. -/
theorem read_start {files : Files} (parts : files.parts = []) (positive : ∀ file ∈ files.writes, 0 < file.first)
    (inOrder : files.writes.Pairwise (·.first < ·.first)) : files.Read ⟨0, 0, 0, []⟩ files.writes := by
  refine ⟨.inl rfl, ?_, fun file => ⟨fun member => ⟨member, positive file member⟩, (·.1)⟩, inOrder⟩
  rintro other (rfl | ⟨count, all⟩)
  · exact Nat.le_refl _
  · have := all 0 count; rw [parts] at this; nomatch this

def machine (state : String) : Event := set ["machine", "server"] state
def deployment : Batch :=
  ⟨1, 1, [["failed"], ["request"], ["command"]], .deploy one, [deployed one, start "mail" "order"], 1⟩
/-- A host publishes its state twice. -/
def before : Batch := ⟨2, 1, [], .observe "server" [machine "not stored"], [machine "not stored"], 1⟩
def after : Batch := ⟨3, 5, [], .observe "server" [machine "stored"], [machine "stored"], 5⟩

def opening (id name : Nat) : File := ⟨name, name, [], id⟩
/-- The write of process 1 arrives after process 2 has opened the log. -/
def lost : File := ⟨2, 3, [⟨2, deployment⟩], 1⟩
def written : File := ⟨3, 6, [⟨3, deployment⟩, ⟨5, before⟩, ⟨6, after⟩], 2⟩
/-- A write without events reserves the name of a compaction, which does not keep the first state of the host. -/
def reserving : File := ⟨7, 8, [], 2⟩
def compaction : Compaction := ⟨8, 8, 1, [(deployed one, 3), (start "mail" "order", 4), (machine "stored", 6)]⟩

def empty : Page := ⟨1, [], true⟩
def page : Page := ⟨5, [(deployed one, 3), (start "mail" "order", 4), (machine "not stored", 5)], true⟩

theorem deployment_computed : deployment.Computed code (· ∈ [empty]) empty empty (fun _ => none) :=
  ⟨⟨.head _, by decide⟩, ⟨.page _ (.head _), by nofun⟩, fun _ _ => ⟨empty, .head _, by decide, rfl⟩, by decide, fun _ _ => rfl, by decide, by nofun⟩

theorem before_computed : before.Computed code (· ∈ [empty]) empty empty (fun _ => none) :=
  ⟨⟨.head _, by decide⟩, ⟨.page _ (.head _), by nofun⟩, fun _ _ => ⟨empty, .head _, by decide, rfl⟩, by decide, fun _ _ => rfl, by decide, by nofun⟩

theorem after_computed : after.Computed code (· ∈ [page]) page page page.log.value :=
  ⟨⟨.head _, by decide⟩, ⟨.page _ (.head _), by nofun⟩, fun _ _ => ⟨page, .head _, by decide, rfl⟩, by decide, fun _ _ => rfl, by decide, by nofun⟩

theorem read_last : Files.Read ⟨[opening 1 1, opening 2 2, opening 3 9], [(compaction, 0)]⟩ compaction [opening 3 9] := by
  refine ⟨.inr ⟨by decide, fun index less => ?_⟩, ?_, fun file => ?_, by decide⟩
  · cases (show index = 0 by simp only [compaction] at less; omega); exact .head _
  · rintro other (rfl | ⟨count, all⟩)
    · exact Nat.zero_le _
    · cases List.mem_singleton.1 (all 0 count); exact Nat.le_refl _
  · constructor
    · intro member; cases List.mem_singleton.1 member; exact ⟨by decide, by decide⟩
    · rintro ⟨member, less⟩
      simp only [List.mem_cons, List.not_mem_nil, or_false] at member
      rcases member with rfl | rfl | rfl
      · exact absurd less (by decide)
      · exact absurd less (by decide)
      · exact .head _

/-- Process 2 replaces process 1, whose write is lost, and orders the deployment again. An app of its host publishes. The process
writes, compacts the log and deletes the files before, and process 3 opens the log. -/
theorem run : ∃ s, Reachable code s ∧ Valid code s.history ∧
    s.history = [⟨3, deployment.transaction, deployment.events⟩, ⟨5, before.transaction, before.events⟩,
      ⟨6, after.transaction, after.events⟩] ∧
    s.files = ⟨[opening 1 1, opening 2 2, opening 3 9], [(compaction, 0)]⟩ ∧ s.replies = [⟨3, deployment⟩] ∧
    (s.processes 3).map (·.events) = some compaction.log := by
  have h := Reachable.step _ _ (.start (code := code)) (.opening 1 (opening 1 1) rfl)
  have h := Reachable.step _ _ h (.create (opening 1 1) (.head _) (by nofun))
  have h := Reachable.step _ _ h (.opened 1 1 ⟨0, 0, 0, []⟩ [opening 1 1] rfl (.head _) rfl (read_start rfl (by decide) (by decide)))
  have h := Reachable.step _ _ h (.read 1 _ empty rfl (by decide) rfl (by decide))
  have h := Reachable.step _ _ h (.page 1 _ empty rfl (.head _) (by decide))
  have h := Reachable.step _ _ h (.compute deployment _ _ _ deployment_computed)
  have h := Reachable.step _ _ h (.compute before _ _ _ before_computed)
  have h := Reachable.step _ _ h (.append 1 _ deployment rfl (.inl (.tail _ (.head _))) (by decide))
  have h := Reachable.step _ _ h (.write 1 _ 1 lost rfl rfl (by decide) (by nofun) rfl)
  have h := Reachable.step _ _ h (.opening 2 (opening 2 2) rfl)
  have h := Reachable.step _ _ h (.create (opening 2 2) (.head _) (by decide))
  have h := Reachable.step _ _ h (.opened 2 2 ⟨0, 0, 0, []⟩ [opening 1 1, opening 2 2] rfl (.head _) rfl (read_start rfl (by decide) (by decide)))
  have h := Reachable.step _ _ h (.append 2 _ deployment rfl (.inl (.tail _ (.head _))) (by decide))
  have h := Reachable.step _ _ h (.append 2 _ before rfl (.inl (.head _)) (by decide))
  have h := Reachable.step _ _ h (.read 2 _ page rfl (by decide) (by decide) (by decide))
  have h := Reachable.step _ _ h (.append 2 _ after rfl (.inr fun _ => ⟨page, page, _, after_computed⟩) (by decide))
  have h := Reachable.step _ _ h (.write 2 _ 3 written rfl rfl (by decide) (by nofun) rfl)
  have h := Reachable.step _ _ h (.create written (.head _) (by decide))
  have h := Reachable.step _ _ h (.created 2 _ written rfl rfl (.head _))
  have h := Reachable.step _ _ h (.reply 2 _ ⟨3, deployment⟩ rfl (.tail _ (.tail _ (.head _))) (by decide) (by nofun))
  have h := Reachable.step _ _ h (.reserve 2 _ 7 8 reserving rfl rfl rfl (by decide) (by decide) (by decide) rfl)
  have h := Reachable.step _ _ h (.create reserving (.head _) (by decide))
  have h := Reachable.step _ _ h (.created 2 _ reserving rfl rfl (.head _))
  have h := Reachable.step _ _ h (.compact 2 _ compaction rfl rfl ⟨7, rfl, by decide⟩ (by decide) (by decide) (by decide)
    (keeps_of (by decide) (by decide)))
  have h := Reachable.step _ _ h (.put (compaction, 0) (.head _))
  have h := Reachable.step _ _ h (.compacted 2 _ compaction rfl rfl fun index less => by
    cases (show index = 0 by simp only [compaction] at less; omega); exact .head _)
  have h := Reachable.step _ _ h (.delete 3 (.tail _ (.head _)))
  have h := Reachable.step _ _ h (.delete 7 (.head _))
  have h := Reachable.step _ _ h (.opening 3 (opening 3 9) rfl)
  have h := Reachable.step _ _ h (.create (opening 3 9) (.head _) (by decide))
  have h := Reachable.step _ _ h (.opened 3 9 compaction [opening 3 9] rfl (.head _) rfl read_last)
  exact ⟨_, h, (invariant h).valid, rfl, rfl, rfl, rfl⟩

/-! ## Reads from a replaced process -/

def order (id : String) : List Event := [set ["order", id] "apple", set ["stock", "apple"] "0"]
/-- Order 17 has the last apple. -/
def sold : History := opened ++ [⟨4, .call "shop" (some "17"), order "17"⟩]
/-- The call for order 18 has read the configuration at position 5, and then the stock at position 3 of a replaced process. -/
def stale : Batch := ⟨2, 5, [["configuration"], ["stock", "apple"]], .call "shop" (some "18"), order "18", 5⟩

/-- Without `after ≤ position` for each page of current events, the batch does not conflict, and the history becomes invalid. -/
theorem stale_read : Valid code sold ∧
    stale.events = stale.transaction.run (fun name input _ => code name input opened.log.value) sold.log ∧
    (∀ event ∈ sold.log, stale.after < event.2 → ¬ stale.Conflicts event.1.key) ∧
    ¬ Valid code (sold ++ [⟨6, stale.transaction, stale.events⟩]) := by
  decide

/-! ## Batches and files from before a compaction -/

/-- The request of `mail` at position 7 is withdrawn at position 10, because `mail` is not declared anymore. -/
def requested : History := sold ++ [
  ⟨6, .call "mail" none, [handled "mail" "order" 4, set ["request", "mail", "resend", "17"] "thank you"]⟩]
def withdrawn : History := let c := { shopOnly with number := 2 }
  requested ++ [⟨8, .deploy c, [deployed c, remove ["handled", "mail", "order"], remove ["request", "mail", "resend", "17"]]⟩]
/-- A compaction of all events. It keeps neither the request nor its removal. -/
def kept : Log := withdrawn.log.filter fun event => withdrawn.log.isCurrent event.1 event.2
/-- The answer of a host that has read the request. -/
def answer : Batch :=
  ⟨3, 7, [], .answer 7 "200", [set ["answer", "mail", "resend", "17"] "200", remove ["request", "mail", "resend", "17"]], 7⟩

/-- Without `compacted ≤ after`, the batch does not conflict after the compaction, and the history becomes invalid. -/
theorem late_batch : Valid code withdrawn ∧ Keeps withdrawn.log kept ∧
    answer.events = answer.transaction.run code requested.log ∧
    (∀ event ∈ kept, answer.after < event.2 → ¬ answer.Conflicts event.1.key) ∧
    ¬ Valid code (withdrawn ++ [⟨11, answer.transaction, answer.events⟩]) :=
  ⟨by decide, keeps_of (by decide) (by decide), by decide⟩

/-- A reader that takes files of two compactions, here the last event of an earlier one, finds the withdrawn request again. -/
theorem mixed : Keeps requested.log requested.log ∧ Keeps withdrawn.log kept ∧
    ¬ Keeps withdrawn.log (requested.log.filter (·.2 = 7) ++ kept) :=
  ⟨keeps_of (by decide) (by decide), keeps_of (by decide) (by decide),
    fun keeps => absurd (keeps.2 ["request", "mail", "resend", "17"]) (by decide)⟩

/-- A compaction that keeps an event but not the later removal of its key. -/
theorem without_removal : ¬ Keeps withdrawn.log (withdrawn.log.filter (·.2 ≠ 10)) :=
  fun keeps => absurd (keeps.2 ["request", "mail", "resend", "17"]) (by decide)

end Locket.Protocol.Example
