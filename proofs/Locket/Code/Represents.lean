import Locket.Code.Basic
import Locket.Code.System
import Locket.Names

/-!
# Representation

What a log of the code stands for in the protocol. The code does not know the transactions of batches, only their events and ids.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (Ordered historyOf batchesOf upto Keeps endOf)

variable {V : Type} (value : V → Value)

/-- Events with the ids of their batches. -/
def tags (batches : List Ordered) : List ((Locket.Event × Nat) × Nat) :=
  batches.flatMap fun ordered => (ordered.batch.events.zipIdx ordered.position).map (·, ordered.batch.id)

def tag (event : log_rs.Ordered V) : (Locket.Event × Nat) × Nat := (view value event, event.batch.val)

/-- A file of the code has the events of one of the protocol. -/
structure IsFile (file : log_rs.File V) (file' : Protocol.File) : Prop where
  first : file.first.val = file'.first
  last : file.last.val = file'.last
  events : file.events.val.map (tag value) = tags file'.batches

/-- What is not durable and not in the current write: the position before it, and its batches. -/
def after (process : Protocol.Process) : Nat × List Ordered := match process.write with
  | none => (process.durable, process.pending)
  | some file => (file.last, process.pending.drop file.batches.length)

/-- The map from each key to the position of its current event. -/
def IsIndex (entries : List (key_rs.Key × key_rs.Position)) (events : Log) : Prop := Ascending (fun a b => a.val < b.val) entries ∧
  ∀ key position, (key, position) ∈ entries ↔ ∃ v, events.current key.val = some (v, position.val)

/-- The size of events in bytes. -/
def bytes (events : List (log_rs.Ordered V)) : Nat := (events.map (·.event.size.val)).sum

/-- A log of the code is one of the protocol. `known` are the batches of the chain. -/
structure Represents (known : List Ordered) (log : log_rs.Log V) (process : Protocol.Process) : Prop where
  events : viewLog value log.events.val = process.events
  pending : (log.events.val.filter (process.durable < ·.position.val)).map (tag value) = tags process.pending
  known : ∀ event ∈ log.events.val, tag value event ∈ tags (known ++ process.pending)
  current : IsIndex log.current.entries process.events
  position : log.position.val = process.position
  /-- No position is taken after the last event, but those that the write reserves. -/
  last : process.position = endOf (after process).1 (after process).2
  durable : log.durable.val = process.durable
  compacted : log.compacted_to.val = process.compacted
  names : ∀ n ∈ log.files.elements, n.val ∈ process.names
  write : log.write.map (·.1.val) = process.write.map (·.last)
  reserved : log.compaction.map (fun (start, last, _) => (start.val, last.val)) = process.reserved.map fun (start, last) => (start + 1, last)
  /-- `pending` is the size of the events that are not durable, and that of the write is the size of its events. -/
  unwritten : log.pending.val = bytes (log.events.val.filter (process.durable < ·.position.val))
  written : ∀ last size, log.write = some (last, size) →
    size.val = bytes (log.events.val.filter fun event => process.durable < event.position.val ∧ event.position.val ≤ last.val)

omit value in
theorem bytes_append (a b : List (log_rs.Ordered V)) : bytes (a ++ b) = bytes a + bytes b := by simp [bytes]

/-- What is after `durable` is up to `last` or after it. -/
theorem bytes_split (events : List (log_rs.Ordered V)) {durable last : Nat} (less : durable ≤ last) :
    bytes (events.filter (durable < ·.position.val)) = bytes (events.filter fun event => durable < event.position.val ∧ event.position.val ≤ last) +
      bytes (events.filter (last < ·.position.val)) := by
  induction events with
  | nil => rfl
  | cons event events ih =>
    simp only [bytes, List.filter_cons] at ih ⊢
    by_cases after : last < event.position.val
    · have : durable < event.position.val := by omega
      simp only [after, this, decide_true, ite_true, List.map_cons, List.sum_cons, Nat.not_le.2 after, and_false, decide_false, Bool.false_eq_true, ite_false, ih]; omega
    · by_cases after' : durable < event.position.val
      · simp only [after, after', decide_true, ite_true, List.map_cons, List.sum_cons, Nat.not_lt.1 after, and_true, decide_false, Bool.false_eq_true, ite_false, ih]; omega
      · simpa only [after, after', false_and, decide_false, Bool.false_eq_true, ite_false] using ih

theorem tags_append (a b : List Ordered) : tags (a ++ b) = tags a ++ tags b := by simp [tags]

theorem tags_view (batches : List Ordered) : (tags batches).map (·.1) = (historyOf batches).log := by
  simp [tags, historyOf, History.log, List.map_flatMap, List.flatMap_map, Ordered.entry, Function.comp_def]

theorem mem_tags {batches : List Ordered} {event : (Locket.Event × Nat) × Nat} : event ∈ tags batches ↔
    ∃ o ∈ batches, event.1 ∈ (historyOf [o]).log ∧ event.2 = o.batch.id := by
  obtain ⟨event, id⟩ := event
  simp only [tags, historyOf, History.log, Ordered.entry, List.mem_flatMap, List.mem_map, Prod.mk.injEq, List.map_cons, List.map_nil,
    List.flatMap_cons, List.flatMap_nil, List.append_nil]
  constructor
  · rintro ⟨o, member, _, held, rfl, rfl⟩; exact ⟨o, member, held, rfl⟩
  · rintro ⟨o, member, held, rfl⟩; exact ⟨o, member, _, held, rfl, rfl⟩

theorem viewLog_tags {events : List (log_rs.Ordered V)} {batches : List Ordered} (h : events.map (tag value) = tags batches) :
    viewLog value events = (historyOf batches).log := by
  rw [← tags_view, ← h]; simp [viewLog, tag]

/-! ## Positions in the list of events -/

def IsSorted (events : List (log_rs.Ordered V)) : Prop := events.Pairwise (·.position.val < ·.position.val)

variable {value}

theorem isSorted_iff {events : List (log_rs.Ordered V)} : IsSorted events ↔ Log.Sorted (viewLog value events) := by
  simp [IsSorted, viewLog, Log.Sorted, List.pairwise_map, view]

theorem Represents.sorted {known : List Ordered} {log : log_rs.Log V} {process : Protocol.Process} (rep : Represents value known log process)
    (sorted : process.events.Sorted) : IsSorted log.events.val :=
  isSorted_iff.2 (rep.events ▸ sorted)

theorem takeWhile_eq_filter {events : List (log_rs.Ordered V)} (sorted : IsSorted events) (position : Nat) :
    events.takeWhile (·.position.val ≤ position) = events.filter (·.position.val ≤ position) ∧
      events.drop (events.takeWhile (·.position.val ≤ position)).length = events.filter (position < ·.position.val) := by
  induction events with
  | nil => simp
  | cons a events ih =>
    have ⟨before, rest⟩ := List.pairwise_cons.1 sorted
    by_cases less : a.position.val ≤ position
    · have ih := ih rest
      refine ⟨by simp [less, ih.1], ?_⟩
      simpa [less, Nat.not_lt.2 less] using ih.2
    · have later : ∀ b ∈ events, position < b.position.val := fun b member => by have := before b member; omega
      have : position < a.position.val := by omega
      simp only [less, decide_false, Bool.false_eq_true, not_false_eq_true, List.takeWhile_cons_of_neg, List.filter_cons_of_neg, this,
        decide_true, List.filter_cons_of_pos, List.length_nil, List.drop_zero, List.cons.injEq, true_and]
      constructor
      · symm; rw [List.filter_eq_nil_iff]; intro b member; have := later b member; simp; omega
      · symm; rw [List.filter_eq_self]; intro b member; simpa using later b member

theorem following_index_ok {log : log_rs.Log V} {position : key_rs.Position} {i : Std.Usize}
    (h : log_rs.Log.following_index log position = ok i) (sorted : IsSorted log.events.val) :
    log.events.val.take i.val = log.events.val.filter (·.position.val ≤ position.val) ∧
      log.events.val.drop i.val = log.events.val.filter (position.val < ·.position.val) := by
  have equal := partition_point_ok h (·.position.val ≤ position.val) (fun a r h => ?_) ?_
  · have ⟨take, drop⟩ := takeWhile_eq_filter sorted position.val
    rw [deref_ok] at equal
    refine ⟨?_, by rw [equal, drop]⟩
    rw [equal, ← take]
    exact List.prefix_iff_eq_take.1 (List.takeWhile_prefix _) |>.symm
  · simp only [log_rs.Log.following_index.closure.Insts.CoreOpsFunctionFnMutTupleShared2OrderedBool.call_mut, bind_ok_iff, ok.injEq] at h
    obtain ⟨b, compared, h⟩ := h
    subst h
    exact position_compares.2.1 compared
  · rw [deref_ok]
    refine List.Pairwise.imp (fun less => ?_) sorted
    simp; omega

theorem range_to_ok {T : Type} {v : alloc.vec.Vec T} {i : Std.Usize} {s : Slice T}
    (h : alloc.vec.Vec.index (core.slice.index.SliceIndexRangeToUsizeSlice T) v { «end» := i } = ok s) :
    i.val ≤ v.val.length ∧ s.val = v.val.take i.val := by
  simp only [alloc.vec.Vec.index, core.slice.index.SliceIndexRangeToUsizeSlice.index] at h
  split at h
  · rename_i less; simp only [ok.injEq] at h; subst h; exact ⟨less, by simp [List.slice, alloc.vec.Vec.val]⟩
  · simp at h

theorem range_ok {T : Type} {v : alloc.vec.Vec T} {i : Std.Usize} {s : Slice T}
    (h : alloc.vec.Vec.index (core.slice.index.SliceIndexRangeFromUsizeSlice T) v { start := i } = ok s) :
    i.val ≤ v.val.length ∧ s.val = v.val.drop i.val := by
  simp only [alloc.vec.Vec.index, core.slice.index.SliceIndexRangeFromUsizeSlice.index] at h
  split at h
  · rename_i less; simp only [ok.injEq] at h; subst h; exact ⟨less, by simp [Slice.drop, alloc.vec.Vec.val]⟩
  · simp at h

/-! ## `clone` -/

theorem event_clone_ok {clone : core.clone.Clone V} (clones : Clones clone) {a b : log_rs.Event V} (h : log_rs.Event.Insts.CoreCloneClone.clone clone a = ok b) : b = a := by
  simp only [log_rs.Event.Insts.CoreCloneClone.clone, bind_ok_iff, lift, ok.injEq] at h
  obtain ⟨k, hk, r, hr, events, he, blobs, hb, size, hs, v, hv, rfl⟩ := h
  have hk := key_clone_ok hk
  have he := vec_clone_ok (fun a b h => by simpa [key_rs.Position.Insts.CoreCloneClone.clone] using h.symm) he
  have hv := clones _ _ hv
  have hb : blobs = a.blobs := vec_clone_ok (fun a b h => by
    have := core.array.CloneArray.clone_spec core.clone.CloneU8 a fun _ _ => rfl
    rw [show core.array.CloneArray.clone core.clone.CloneU8 a = ok b from h] at this
    simpa [eq_comm] using this) hb
  subst hk he hv hb hr hs
  rfl

theorem ordered_clones {clone : core.clone.Clone V} (clones : Clones clone) : Clones (log_rs.Ordered.Insts.CoreCloneClone clone) := by
  intro a b h
  simp only [log_rs.Ordered.Insts.CoreCloneClone.clone, bind_ok_iff, lift, ok.injEq] at h
  obtain ⟨p, hp, t, ht, i, hi, e, he, rfl⟩ := h
  have he := event_clone_ok clones he
  simp only [key_rs.Position.Insts.CoreCloneClone.clone, ok.injEq] at hp
  subst he hp ht hi
  rfl

/-! ## `push` -/

theorem current_concat (events : Log) (event : Locket.Event × Nat) (key : Key) : Log.current (events ++ [event]) key =
    if event.1.key = key then event.1.value.map (·, event.2) else events.current key := by
  unfold Log.current
  rw [List.findRev?_eq_find?_reverse, List.reverse_append, List.findRev?_eq_find?_reverse]
  split
  · rename_i same; simp [same]
  · rename_i other; simp [other]

theorem push_event_ok {log log' : log_rs.Log V} {event : log_rs.Ordered V} (h : log_rs.Log.push log event = ok log') :
    ∃ events current, log' = { log with events, current } ∧ events.val = log.events.val ++ [event] ∧
      ∀ view, IsIndex log.current.entries view → IsIndex current.entries (view ++ [Code.view value event]) := by
  simp only [log_rs.Log.push, bind_ok_iff] at h
  obtain ⟨current, changed, events, pushed, h⟩ := h
  simp only [ok.injEq] at h
  subst h
  refine ⟨events, current, rfl, push_ok pushed, fun l ⟨ascending, index⟩ => ?_⟩
  split at changed
  · rename_i removal
    simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at changed
    obtain ⟨old, _, removed, rfl⟩ := changed
    have ⟨ascending, mem⟩ := map_remove_ok key_orders removed ascending
    refine ⟨ascending, fun key position => ?_⟩
    rw [mem, current_concat, index]
    by_cases same : event.event.key = key
    · simp [same, view, viewEvent, removal]
    · have : event.event.key.val ≠ key.val := fun h => same (key_ext h)
      simp [view, viewEvent, this, Ne.symm same]
  · rename_i removal
    simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at changed
    obtain ⟨k, cloned, old, _, inserted, rfl⟩ := changed
    cases key_clone_ok cloned
    have ⟨ascending, mem, _⟩ := map_insert_ok key_orders inserted ascending
    refine ⟨ascending, fun key position => ?_⟩
    rw [mem, current_concat, index]
    by_cases same : event.event.key = key
    · simp [same, view, viewEvent, removal, UScalar.eq_equiv, eq_comm]
    · have : event.event.key.val ≠ key.val := fun h => same (key_ext h)
      simp [view, viewEvent, this, Ne.symm same]

end Locket.Code
