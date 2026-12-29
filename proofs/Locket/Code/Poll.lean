import Locket.Code.Represents

/-!
# `poll`, `created` and `exists`
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (Ordered File Follows historyOf batchesOf upto Keeps endOf)

variable {V : Type} {value : V → Value} {clone : core.clone.Clone V} {log log' : log_rs.Log V} {process : Protocol.Process}
  {known : List Ordered}

/-- The code ends a write where the id of the batches changes. The batches with one id that follow each other are written together. -/
theorem tags_takeWhile {batches : List Ordered} (nonempty : ∀ o ∈ batches, o.batch.events ≠ []) (id : Nat) :
    (tags batches).takeWhile (·.2 = id) = tags (batches.takeWhile (·.batch.id = id)) := by
  induction batches with
  | nil => rfl
  | cons o batches ih =>
    have ih := ih fun o member => nonempty o (by simp [member])
    have split : tags (o :: batches) = tags [o] ++ tags batches := tags_append [o] batches
    have ids : ∀ event ∈ tags [o], event.2 = o.batch.id := fun event member => by
      obtain ⟨other, held, _, same⟩ := mem_tags.1 member
      rw [same, List.mem_singleton.1 held]
    rw [split]
    by_cases same : o.batch.id = id
    · rw [List.takeWhile_append_of_pos fun event member => by simp [ids event member, same], ih, List.takeWhile_cons_of_pos (by simpa using same)]
      exact (tags_append [o] _).symm
    · rw [List.takeWhile_cons_of_neg (by simpa using same)]
      cases equal : tags [o] with
      | nil =>
        have := nonempty o (by simp)
        simp [tags] at equal
        exact absurd equal this
      | cons event rest =>
        have := ids event (by simp [equal])
        rw [List.cons_append, List.takeWhile_cons_of_neg (by simpa [this] using same)]; rfl

theorem bytes_drop {events : List (log_rs.Ordered V)} {i j k : Nat} (first : i ≤ j) (second : j ≤ k) :
    bytes ((events.drop i).take (k - i)) = bytes ((events.drop i).take (j - i)) + bytes ((events.drop j).take (k - j)) := by
  rw [← bytes_append, show k - i = (j - i) + (k - j) by omega, List.take_add, List.drop_drop, show i + (j - i) = j by omega]

theorem batch_size_ok {start «end» size : Std.Usize} (h : log_rs.Log.batch clone log start = ok («end», size)) :
    start.val ≤ «end».val ∧ size.val = bytes ((log.events.val.drop start.val).take («end».val - start.val)) := by
  refine loop_rule h (fun (i, size) => start.val ≤ i.val ∧ size.val = bytes ((log.events.val.drop start.val).take (i.val - start.val)))
    (fun (i, size) => start.val ≤ i.val ∧ size.val = bytes ((log.events.val.drop start.val).take (i.val - start.val)))
    (fun s => log.events.val.length - s.1.val) ⟨Nat.le_refl _, by simp [bytes]⟩ fun (i, size) x ⟨order, same⟩ step => ?_
  simp only [log_rs.Log.batch_loop.body] at step
  split at step
  · rename_i less
    have less : i.val < log.events.val.length := by simpa [UScalar.lt_equiv] using less
    simp only [bind_ok_iff] at step
    obtain ⟨o, index, _, _, step⟩ := step
    have index := index_ok index
    split at step
    · simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨size', more, next, added, rfl⟩ := step
      have more := add_ok more
      have added : next.val = i.val + 1 := add_ok added
      refine ⟨⟨show start.val ≤ next.val by omega, ?_⟩, show log.events.val.length - next.val < log.events.val.length - i.val by omega⟩
      rw [bytes_drop order (by omega : i.val ≤ next.val), ← same, more, added, List.drop_eq_getElem_cons less, Nat.add_sub_cancel_left]
      rw [List.getElem?_eq_getElem less] at index; cases index
      rfl
    · simp only [ok.injEq] at step; subst step; exact ⟨order, same⟩
  · simp only [ok.injEq] at step; subst step; exact ⟨order, same⟩

theorem batch_ok {start «end» size : Std.Usize} (h : log_rs.Log.batch clone log start = ok («end», size)) {first : log_rs.Ordered V}
    (there : log.events.val[start.val]? = some first) :
    «end».val = start.val + ((log.events.val.drop start.val).takeWhile (·.batch.val = first.batch.val)).length := by
  let count (i : Nat) := ((log.events.val.drop i).takeWhile (·.batch.val = first.batch.val)).length
  refine loop_rule h (fun (i, _) => i.val + count i.val = start.val + count start.val) (fun (i, _) => i.val = start.val + count start.val)
    (fun s => log.events.val.length - s.1.val) rfl fun (i, size) x same step => ?_
  simp only [log_rs.Log.batch_loop.body] at step
  dsimp only at same
  split at step
  · rename_i less
    simp only [bind_ok_iff] at step
    obtain ⟨o, index, o', index', step⟩ := step
    have index := index_ok index; have index' := index_ok index'
    rw [there] at index'; cases index'
    have less : i.val < log.events.val.length := by simpa [UScalar.lt_equiv] using less
    have split : log.events.val.drop i.val = o :: log.events.val.drop (i.val + 1) := by
      rw [List.drop_eq_getElem_cons less]; rw [List.getElem?_eq_getElem less] at index; cases index; rfl
    split at step
    · rename_i equal
      simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨_, _, next, added, rfl⟩ := step
      have added := add_ok added
      have : count i.val = count (i.val + 1) + 1 := by simp only [count]; rw [split, List.takeWhile_cons_of_pos (by simp [equal])]; rfl
      change next.val + count next.val = _ ∧ log.events.val.length - next.val < log.events.val.length - i.val
      rw [show next.val = i.val + 1 from added]
      exact ⟨by omega, by omega⟩
    · rename_i other
      simp only [ok.injEq] at step; subst step
      have : count i.val = 0 := by
        simp only [count]; rw [split, List.takeWhile_cons_of_neg (by simpa [UScalar.eq_equiv] using other)]; rfl
      change i.val = _; omega
  · rename_i less
    simp only [ok.injEq] at step; subst step
    have : count i.val = 0 := by
      simp only [count]; rw [List.drop_eq_nil_iff.2 (by simpa [UScalar.lt_equiv] using less)]; rfl
    change i.val = _; omega

theorem poll_loop_size_ok {start i size : Std.Usize}
    (h : log_rs.Log.poll_loop0 clone log.events log.current log.blobs log.position log.durable log.compacted_to log.pending log.ready_at
      log.write_at log.look_at log.write log.files log.written log.compacted log.compaction log.is_replaced start start 0#usize = ok (i, size)) :
    size.val = bytes ((log.events.val.drop start.val).take (i.val - start.val)) := by
  refine (loop_rule h (fun (i, size) => start.val ≤ i.val ∧ size.val = bytes ((log.events.val.drop start.val).take (i.val - start.val)))
    (fun (i, size) => start.val ≤ i.val ∧ size.val = bytes ((log.events.val.drop start.val).take (i.val - start.val)))
    (fun s => log.events.val.length - s.1.val) ⟨Nat.le_refl _, by simp [bytes]⟩ fun (i, size) x ⟨order, same⟩ step => ?_).2
  simp only [log_rs.Log.poll_loop0.body] at step
  split at step
  · rename_i less
    have less : i.val < log.events.val.length := by simpa [UScalar.lt_equiv] using less
    simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨next, batch, found, step⟩ := step
    have ⟨order', size'⟩ := batch_size_ok (log := log) found
    have found := batch_ok (log := log) found (List.getElem?_eq_getElem less)
    have progress : i.val < next.val := by
      rw [found, List.drop_eq_getElem_cons less, List.takeWhile_cons_of_pos (by simp)]; simp
    have further : ∀ total : Std.Usize, size + batch = ok total → start.val ≤ next.val ∧
        total.val = bytes ((log.events.val.drop start.val).take (next.val - start.val)) := fun total added => by
      rw [bytes_drop order order', ← same, ← size', add_ok added]; exact ⟨by omega, rfl⟩
    split at step
    · simp only [bind_ok_iff] at step
      obtain ⟨_, added, _, _, step⟩ := step
      split at step <;> simp only [ok.injEq] at step <;> subst step
      · exact ⟨order, same⟩
      · exact ⟨further _ added, by simp only; omega⟩
    · simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨_, added, rfl⟩ := step
      exact ⟨further _ added, by simp only; omega⟩
  · simp only [ok.injEq] at step; subst step; exact ⟨order, same⟩

theorem tags_length_append (a b : List Ordered) : (tags (a ++ b)).length = (tags a).length + (tags b).length := by
  rw [tags_append, List.length_append]

/-- A write ends after a batch. -/
theorem poll_loop_ok {start i size : Std.Usize} {size₀ : Std.Usize} {batches : List Ordered} (nonempty : ∀ o ∈ batches, o.batch.events ≠ [])
    (same : (log.events.val.drop start.val).map (tag value) = tags batches)
    (h : log_rs.Log.poll_loop0 clone log.events log.current log.blobs log.position log.durable log.compacted_to log.pending log.ready_at
      log.write_at log.look_at log.write log.files log.written log.compacted log.compaction log.is_replaced start start size₀ = ok (i, size)) :
    ∃ count ≤ batches.length, i.val = start.val + (tags (batches.take count)).length ∧ (start.val < log.events.val.length → start.val < i.val) := by
  refine loop_rule h (fun (i, _) => ∃ count ≤ batches.length, i.val = start.val + (tags (batches.take count)).length)
    (fun (i, _) => ∃ count ≤ batches.length, i.val = start.val + (tags (batches.take count)).length ∧ (start.val < log.events.val.length → start.val < i.val))
    (fun s => log.events.val.length - s.1.val) ⟨0, by simp, by simp [tags]⟩ fun (i, size) x ⟨count, bound, place⟩ step => ?_
  simp only [log_rs.Log.poll_loop0.body] at step
  split at step
  · rename_i less
    have less : i.val < log.events.val.length := by simpa [UScalar.lt_equiv] using less
    simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨next, batch, found, step⟩ := step
    have found := batch_ok (log := log) found (List.getElem?_eq_getElem less)
    have rest : (log.events.val.drop i.val).map (tag value) = tags (batches.drop count) := by
      rw [place, ← List.drop_drop, List.map_drop, same]
      conv => lhs; arg 2; rw [← List.take_append_drop count batches]
      rw [tags_append, List.drop_left]
    let more := (batches.drop count).takeWhile (·.batch.id = log.events.val[i.val].batch.val)
    have grown : next.val = i.val + (tags more).length := by
      rw [found, ← tags_takeWhile (fun o member => nonempty o (List.mem_of_mem_drop member)), ← rest, List.takeWhile_map, List.length_map]
      rfl
    have progress : i.val < next.val := by
      rw [found, List.drop_eq_getElem_cons less, List.takeWhile_cons_of_pos (by simp)]; simp
    have taken : batches.take (count + more.length) = batches.take count ++ more := by
      rw [List.take_add]; exact congrArg _ (List.prefix_iff_eq_take.1 (List.takeWhile_prefix _)).symm
    have further : ∃ count ≤ batches.length, next.val = start.val + (tags (batches.take count)).length := by
      refine ⟨count + more.length, ?_, by rw [taken, tags_length_append]; omega⟩
      have := (List.takeWhile_prefix (p := fun o : Ordered => decide (o.batch.id = log.events.val[i.val].batch.val)) (l := batches.drop count)).length_le
      rw [List.length_drop] at this
      simp only [more]; omega
    split at step
    · rename_i later
      simp only [bind_ok_iff] at step
      obtain ⟨_, _, _, _, step⟩ := step
      split at step <;> simp only [ok.injEq] at step <;> subst step
      · exact ⟨count, bound, place, fun _ => by simpa [UScalar.lt_equiv] using later⟩
      · exact ⟨further, by simp only; omega⟩
    · simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨_, _, rfl⟩ := step
      exact ⟨further, by simp only; omega⟩
  · rename_i less
    simp only [ok.injEq] at step; subst step
    exact ⟨count, bound, place, fun some => by have : ¬ i.val < log.events.val.length := by simpa [UScalar.lt_equiv] using less
                                               omega⟩

/-- Positions are taken one after another. -/
theorem take_positions_ok {count : Std.Usize} {p last : key_rs.Position}
    (h : log_rs.Log.poll_loop1 { start := 0#usize, «end» := count } p = ok last) : last.val = p.val + count.val := by
  refine loop_rule h (fun (iter, p') => iter.«end» = count ∧ iter.start.val ≤ count.val ∧ p'.val = p.val + iter.start.val) (fun last => last.val = p.val + count.val)
    (fun s => count.val - s.1.start.val) ⟨rfl, by simp, by simp⟩ fun (iter, p') x ⟨«end», bound, place⟩ step => ?_
  simp only [log_rs.Log.poll_loop1.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, iter', called, step⟩ := step
  have next := core.iter.range.IteratorRange.next_UScalar_spec (cloneInst := core.clone.CloneUsize) (partialOrdInst := core.cmp.PartialOrdUsize)
    (fun _ => rfl) (fun _ _ => by simp [core.cmp.impls.PartialOrdUsize.lt]) iter
  rw [show core.iter.range.IteratorRange.next _ iter = _ from called] at next
  simp only [WP.spec_ok, WP.uncurry'_pair] at next
  obtain ⟨next, end'⟩ := next
  rw [«end»] at next end'
  split at next <;> obtain ⟨rfl, next⟩ := next
  · simp only [bind_ok_iff, ok.injEq] at step
    obtain ⟨p₁, more, rfl⟩ := step
    have := next_position_ok more
    exact ⟨⟨end', by omega, by omega⟩, by simp only; omega⟩
  · simp only [ok.injEq] at step; subst step
    change p'.val = _; omega

theorem to_vec_ok {T : Type} {inst : core.clone.Clone T} (clones : Clones inst) {s : Slice T} {v : alloc.vec.Vec T}
    (h : alloc.slice.Slice.to_vec inst s = ok v) : v.val = s.val := by
  simp only [alloc.slice.Slice.to_vec, bind_tc_eq, bind_ok_iff, ok.injEq] at h
  obtain ⟨s', cloned, rfl⟩ := h
  have := vec_clone_ok clones (v := { slice := s }) (v' := { slice := s' }) (by simp [alloc.vec.CloneVec.clone, bind_tc_eq, cloned])
  cases this; rfl

/-- The process creates a file. It is a step `write` or `reserve` of the protocol. -/
def Writes (id : Nat) (process process' : Protocol.Process) (file : File) : Prop :=
  (∃ count, 0 < count ∧ process.pending ≠ [] ∧ file = process.file id count (((process.pending.take count).getLast?.map (·.last)).getD 0) ∧
    process' = { process with write := some file }) ∨
  ∃ start last, process.reserved = none ∧ process.durable < start ∧ process.position ≤ start ∧ start < last ∧
    file = process.file id process.pending.length last ∧
    process' = { process with write := some file, position := last, reserved := some (start, last) }

variable (value known) in
def Polled (id : Nat) (process : Protocol.Process) (log : log_rs.Log V) : log_rs.Action V × log_rs.Log V → Prop
  | (.Create n file, log') => ∃ process' file', n = file.first ∧ IsFile value file file' ∧ Writes id process process' file' ∧
      Represents value known log' process'
  | (.Look _, log') => Represents value known log' process ∧ process.write = none
  | (_, log') => Represents value known log' process ∧ log'.is_replaced = log.is_replaced

theorem polled_same (rep : Represents value known log process) {at_ : Std.U64} : Represents value known { log with look_at := at_ } process :=
  { rep with }

theorem slice_ok {T : Type} {v : alloc.vec.Vec T} {i j : Std.Usize} {s : Slice T}
    (h : alloc.vec.Vec.index (core.slice.index.SliceIndexRangeUsizeSlice T) v { start := i, «end» := j } = ok s) :
    i.val ≤ j.val ∧ j.val ≤ v.val.length ∧ s.val = (v.val.drop i.val).take (j.val - i.val) := by
  simp only [alloc.vec.Vec.index, core.slice.index.SliceIndexRangeUsizeSlice.index] at h
  split at h
  · rename_i less; simp only [ok.injEq] at h; subst h; exact ⟨less.1, less.2, by simp [List.slice, alloc.vec.Vec.val]⟩
  · simp at h

theorem tags_length_pos {batches : List Ordered} (nonempty : ∀ o ∈ batches, o.batch.events ≠ []) : (tags batches).length = 0 ↔ batches = [] := by
  cases batches with
  | nil => simp [tags]
  | cons o batches =>
    have := List.length_pos_iff.2 (nonempty o (by simp))
    simp only [tags, List.flatMap_cons, List.length_append, List.length_map, List.length_zipIdx, reduceCtorEq, iff_false]; omega

/-- The last event of batches has their last position. -/
theorem tags_last {batches : List Ordered} (nonempty : ∀ o ∈ batches, o.batch.events ≠ []) :
    (tags batches).getLast?.map (·.1.2) = batches.getLast?.map (·.last) := by
  cases batches using append_induction with
  | nil => rfl
  | append batches o =>
    have := nonempty o (by simp)
    cases events : o.batch.events using append_induction with
    | nil => exact absurd events this
    | append events event =>
      rw [tags_append]
      simp [tags, events, List.zipIdx_append, Ordered.last]

/-- What a write has read from the list of events. -/
structure Cut (log : log_rs.Log V) (process : Protocol.Process) (start «end» size : Std.Usize) (events : alloc.vec.Vec (log_rs.Ordered V)) (count : Nat) : Prop where
  bound : count ≤ process.pending.length
  events : events.val.map (tag value) = tags (process.pending.take count)
  some : start.val < log.events.val.length → 0 < count
  isEmpty : process.pending = [] ↔ log.events.val.length ≤ start.val
  order : start.val ≤ «end».val ∧ «end».val ≤ log.events.val.length
  whole : «end».val = log.events.val.length → process.pending.take count = process.pending
  last : ∀ i event, 0 < count → i + 1 = «end».val → log.events.val[i]? = Option.some event →
    event.position.val = endOf process.durable (process.pending.take count)
  size : ∀ last : Nat, last = endOf process.durable (process.pending.take count) ∨
      process.pending.take count = process.pending ∧ endOf process.durable process.pending ≤ last →
    size.val = bytes (log.events.val.filter fun event => process.durable < event.position.val ∧ event.position.val ≤ last)

theorem cut_ok (clones : Clones clone) (rep : Represents value known log process) (sorted : process.events.Sorted)
    (follows : Follows process.durable process.pending) {log₁ log₂ : log_rs.Log V} (same₁ : log₁.events = log.events) (same₂ : log₂.events = log.events)
    {start «end» size s} {events : alloc.vec.Vec (log_rs.Ordered V)}
    (index : log_rs.Log.following_index log₁ log.durable = ok start)
    (h : log_rs.Log.poll_loop0 clone log₂.events log₂.current log₂.blobs log₂.position log₂.durable log₂.compacted_to log₂.pending log₂.ready_at
      log₂.write_at log₂.look_at log₂.write log₂.files log₂.written log₂.compacted log₂.compaction log₂.is_replaced start start 0#usize = ok («end», size))
    (range : alloc.vec.Vec.index (core.slice.index.SliceIndexRangeUsizeSlice (log_rs.Ordered V)) log.events { start, «end» } = ok s)
    (copied : alloc.slice.Slice.to_vec (log_rs.Ordered.Insts.CoreCloneClone clone) s = ok events) :
    ∃ count, Cut (value := value) log process start «end» size events count := by
  have sorted' := rep.sorted sorted
  have nonempty := Protocol.follows_nonempty follows
  have later := (following_index_ok index (same₁ ▸ sorted')).2
  rw [same₁, rep.durable] at later
  have same : (log.events.val.drop start.val).map (tag value) = tags process.pending := by rw [later, rep.pending]
  obtain ⟨count, bound, place, progress⟩ := poll_loop_ok (value := value) (log := log₂) nonempty (same₂ ▸ same) h
  rw [same₂] at progress
  obtain ⟨less, most, part⟩ := slice_ok range
  have parts : tags process.pending = tags (process.pending.take count) ++ tags (process.pending.drop count) := by
    rw [← tags_append, List.take_append_drop]
  have length := congrArg List.length same
  rw [List.length_map, List.length_drop, parts, List.length_append] at length
  have taken : ((log.events.val.drop start.val).take («end».val - start.val)).map (tag value) = tags (process.pending.take count) := by
    rw [List.map_take, same, parts, List.take_left' (by omega)]
  have nonempty' : ∀ o ∈ process.pending.take count, o.batch.events ≠ [] := fun o member => nonempty o (List.mem_of_mem_take member)
  refine ⟨count, bound, by rw [to_vec_ok (ordered_clones clones) copied, part, taken], fun some => ?_, ?_, ⟨less, most⟩, fun whole => ?_, fun i event some place' there => ?_, fun last' upto => ?_⟩
  · have := progress some
    rcases Nat.eq_zero_or_pos count with rfl | positive
    · simp [tags] at place; omega
    · exact positive
  · rw [← tags_length_pos nonempty, parts, List.length_append]; omega
  · have : (tags (process.pending.drop count)).length = 0 := by omega
    have := (tags_length_pos fun o member => nonempty o (List.mem_of_mem_drop member)).1 this
    conv => rhs; rw [← List.take_append_drop count process.pending, this, List.append_nil]
  · have some' : process.pending.take count ≠ [] := by
      intro none
      rcases List.take_eq_nil_iff.1 none with zero | none
      · omega
      · rw [none] at bound; simp at bound; omega
    have positive := mt (tags_length_pos nonempty').1 some'
    have last := tags_last nonempty'
    rw [← taken, List.getLast?_map, List.getLast?_eq_getElem?, List.length_take, List.length_drop, List.getElem?_take_of_lt (by omega),
      List.getElem?_drop, show start.val + (min («end».val - start.val) (log.events.val.length - start.val) - 1) = i by omega, there] at last
    simp only [Option.map_some, tag, view] at last
    simp [endOf, ← last]
  · have rest : ((log.events.val.drop start.val).drop («end».val - start.val)).map (tag value) = tags (process.pending.drop count) := by
      rw [List.map_drop, same, parts, List.drop_left' (by omega)]
    have bounds := Protocol.follows_append.1 ((List.take_append_drop count process.pending).symm ▸ follows)
    have all : log.events.val.filter (fun event => process.durable < event.position.val ∧ event.position.val ≤ last') =
        (log.events.val.drop start.val).take («end».val - start.val) := by
      have : log.events.val.filter (fun event => process.durable < event.position.val ∧ event.position.val ≤ last') =
          (log.events.val.drop start.val).filter (·.position.val ≤ last') := by
        rw [later, List.filter_filter]; refine List.filter_congr fun event _ => ?_; simp [and_comm]
      rw [this]
      conv => lhs; rw [← List.take_append_drop («end».val - start.val) (log.events.val.drop start.val), List.filter_append]
      rw [List.filter_eq_self.2 fun event member => ?_, List.filter_eq_nil_iff.2 fun event member => ?_, List.append_nil]
      · have := List.mem_map_of_mem (f := tag value) member
        rw [rest] at this
        obtain ⟨o, held, there, _⟩ := mem_tags.1 this
        have := (Protocol.mem_ordered there).1; have := ((Protocol.follows_bounds bounds.2).2 o held).1
        rcases upto with rfl | ⟨whole, _⟩
        · simp only [tag, view] at *; simp only [decide_eq_true_eq]; omega
        · have : process.pending.drop count = [] := by
            have := congrArg List.length whole; rw [List.length_take] at this; exact List.drop_eq_nil_iff.2 (by omega)
          rw [this] at held; cases held
      · have := List.mem_map_of_mem (f := tag value) member
        rw [taken] at this
        obtain ⟨o, held, there, _⟩ := mem_tags.1 this
        have := (Protocol.mem_ordered there).2; have := ((Protocol.follows_bounds bounds.1).2 o held).2.2
        have : endOf process.durable (process.pending.take count) ≤ last' := by
          rcases upto with rfl | ⟨whole, less⟩
          · exact Nat.le_refl _
          · rwa [whole]
        simp only [tag, view] at *; simp only [decide_eq_true_eq]; omega
    rw [all]
    have := poll_loop_size_ok (log := log₂) h
    rwa [same₂] at this

theorem write_ok (id : Nat) (rep : Represents value known log process) (idle : process.write = none)
    {n last : key_rs.Position} {start «end» size : Std.Usize} {events count} (cut : Cut (value := value) log process start «end» size events count)
    (some : 0 < count) (next : n.val = log.durable.val + 1) (is_last : last.val = endOf process.durable (process.pending.take count)) {write_at look_at} :
    Polled value known id process log (.Create n { first := n, last, events },
      { log with write_at, look_at, write := Option.some (last, size) }) := by
  have some' : process.pending.take count ≠ [] := by
    intro none
    rcases List.take_eq_nil_iff.1 none with zero | none
    · omega
    · have := cut.bound; rw [none] at this; simp at this; omega
  have is_last' : last.val = (((process.pending.take count).getLast?.map (·.last)).getD 0) := by
    rw [is_last, endOf, List.getLast?_eq_some_getLast some']; rfl
  have order : process.position = endOf last.val (process.pending.drop count) := by
    have := rep.last
    simp only [after, idle] at this
    rw [this, is_last, ← Protocol.endOf_append, List.take_append_drop]
  refine ⟨{ process with write := Option.some (process.file id count last.val) }, process.file id count last.val, rfl, ⟨?_, rfl, cut.events⟩,
    .inl ⟨count, some, fun none => some' (by rw [none, List.take_nil]), by rw [is_last'], rfl⟩, ?_⟩
  · change n.val = process.durable + 1; rw [next, rep.durable]
  · exact { rep with
      last := by
        change process.position = endOf last.val (process.pending.drop (process.pending.take count).length)
        rw [List.length_take, Nat.min_eq_left cut.bound, order]
      write := rfl
      written := by rintro _ _ ⟨rfl⟩; exact cut.size _ (.inl is_last) }

theorem reserve_ok (id : Nat) (rep : Represents value known log process) (free : process.reserved = none)
    {n p start last : key_rs.Position} {start' «end» size : Std.Usize} {events count} (cut : Cut (value := value) log process start' «end» size events count)
    (whole : «end».val = log.events.val.length) (next : n.val = log.durable.val + 1)
    (after : log.durable.val < p.val) (taken : log.position.val ≤ p.val) (first : start.val = p.val + 1) (less : p.val < last.val)
    (position : process.position = endOf process.durable process.pending) {write_at look_at now} :
    Polled value known id process log (.Create n { first := n, last, events },
      { log with position := last, write_at, look_at, write := Option.some (last, size), compaction := Option.some (start, last, now) }) := by
  have whole := cut.whole whole
  refine ⟨{ process with write := Option.some (process.file id process.pending.length last.val), position := last.val, reserved := Option.some (p.val, last.val) },
    process.file id process.pending.length last.val, rfl, ⟨?_, rfl, ?_⟩,
    .inr ⟨p.val, last.val, free, rep.durable ▸ after, rep.position ▸ taken, less, rfl, rfl⟩, ?_⟩
  · change n.val = process.durable + 1; rw [next, rep.durable]
  · change events.val.map (tag value) = tags (process.pending.take process.pending.length)
    rw [cut.events, whole, List.take_length]
  · exact { rep with
      position := rfl
      last := by
        change last.val = endOf last.val (process.pending.drop (process.pending.take process.pending.length).length)
        simp [endOf]
      write := rfl
      reserved := by simp [first]
      written := by
        rintro _ _ ⟨rfl⟩
        refine cut.size _ (.inr ⟨whole, ?_⟩)
        have := rep.position; omega }

theorem poll_ok (clones : Clones clone) (id : Nat) (rep : Represents value known log process) (sorted : process.events.Sorted)
    (follows : Follows process.durable process.pending) (idle : log.is_replaced = true ∨ process.write = none) {now : Std.U64} {action}
    (h : log_rs.Log.poll clone log now = ok (action, log')) : Polled value known id process log (action, log') := by
  have sorted' := rep.sorted sorted
  have nonempty := Protocol.follows_nonempty follows
  simp only [log_rs.Log.poll] at h
  split at h
  · simp only [ok.injEq, Prod.mk.injEq] at h; obtain ⟨rfl, rfl⟩ := h; exact ⟨rep, rfl⟩
  rename_i running
  have idle := idle.resolve_left running
  have last := rep.last
  simp only [after, idle] at last
  simp only [bind_ok_iff] at h
  obtain ⟨_, _, _, _, _, _, h⟩ := h
  split at h
  · simp only [ok.injEq, Prod.mk.injEq] at h; obtain ⟨rfl, rfl⟩ := h; exact ⟨rep, rfl⟩
  simp only [bind_ok_iff] at h
  obtain ⟨look, _, _, _, _, _, due, isDue, n, next, equal, compared, h⟩ := h
  have next := next_position_ok next
  have compared := position_eq_ok compared
  have free : due = true → log.compaction = none := by
    rintro rfl
    split at isDue
    · rename_i none'; simpa using none'
    · simp at isDue
  have unreserved : log.compaction = none → process.reserved = none := fun none' => by
    have := rep.reserved; rw [none'] at this; simpa [eq_comm] using this
  have durable_le := (Protocol.follows_bounds follows).1
  have empty : log.position.val = log.durable.val → process.pending = [] := fun same => by
    cases batches : process.pending with
    | nil => rfl
    | cons o _ =>
      have := (Protocol.follows_bounds follows).2 o (by simp [batches])
      rw [rep.position, rep.durable] at same; omega
  split at h
  · rename_i same
    rw [compared] at same
    have same : log.position.val = log.durable.val := by simpa using same
    have none' := empty same
    split at h
    · rename_i isDue
      have free := unreserved (free isDue)
      simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at h
      obtain ⟨p, rfl, _, _, _, _, start, index, «end», size, loop, s, range, events, copied, h⟩ := h
      obtain ⟨count, cut⟩ := cut_ok (value := value) (log₂ := { log with position := n, write_at := _, look_at := look }) clones rep sorted follows rfl rfl index loop range copied
      have long := cut.isEmpty.1 none'
      have order := cut.order
      have whole : «end».val = log.events.val.length := by omega
      have whole' : «end» = log.events.len := UScalar.eq_of_val_eq (by simpa using whole)
      have least : ¬ «end» < log.events.len := by rw [whole']; exact fun h => absurd (UScalar.lt_equiv _ _ |>.1 h) (Nat.lt_irrefl _)
      rw [ite_eq_left whole'] at h
      simp only [bind_ok_iff, ite_eq_right least, ok.injEq, Prod.mk.injEq] at h
      obtain ⟨_, _, _, _, _, _, _, _, parts, added, first, next', last', taken, rfl, rfl⟩ := h
      have next' := next_position_ok next'; have taken := take_positions_ok taken; have added := add_ok added
      exact reserve_ok id rep free cut whole next (by omega) (by omega) next' (by rw [taken, added]; simp) last
    · split at h <;> simp only [ok.injEq, Prod.mk.injEq] at h <;> obtain ⟨rfl, rfl⟩ := h
      · exact ⟨polled_same rep, idle⟩
      · exact ⟨polled_same rep, rfl⟩
  · rename_i other
    rw [compared] at other
    have other : log.position.val ≠ log.durable.val := by simpa using other
    have some' : process.pending ≠ [] := fun none => other (by rw [rep.position, rep.durable, last, none]; rfl)
    simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at h
    obtain ⟨p, rfl, _, _, _, _, start, index, «end», size, loop, s, range, events, copied, h⟩ := h
    obtain ⟨count, cut⟩ := cut_ok (value := value) (log₂ := { log with write_at := _, look_at := look }) clones rep sorted follows rfl rfl index loop range copied
    have order := cut.order
    have positive := cut.some (Nat.lt_of_not_le (mt cut.isEmpty.2 some'))
    have all : ¬ «end» < log.events.len → log.position.val = endOf process.durable (process.pending.take count) := fun least => by
      have : «end».val = log.events.val.length := by
        have : ¬ «end».val < log.events.val.length := by simpa [UScalar.lt_equiv] using least
        omega
      rw [cut.whole this, rep.position, last]
    split at h
    · rename_i isDue
      have free := unreserved (free isDue)
      split at h
      · rename_i whole
        have least : ¬ «end» < log.events.len := by rw [whole]; exact fun h => absurd (UScalar.lt_equiv _ _ |>.1 h) (Nat.lt_irrefl _)
        simp only [bind_ok_iff, ite_eq_right least, ok.injEq, Prod.mk.injEq] at h
        obtain ⟨_, _, _, _, _, _, _, _, parts, added, first, next', last', taken, rfl, rfl⟩ := h
        have next' := next_position_ok next'; have taken := take_positions_ok taken; have added := add_ok added
        refine reserve_ok id rep free cut (by rw [whole]; simp) next ?_ (Nat.le_refl _) next' (by rw [taken, added]; simp) last
        rw [rep.position, rep.durable] at other ⊢; omega
      · split at h
        · simp only [bind_ok_iff, ok.injEq, Prod.mk.injEq] at h
          obtain ⟨i, before, event, there, rfl, rfl⟩ := h
          exact write_ok id rep idle cut positive next (cut.last _ _ positive (by have := sub_ok before; simp at this; omega) (index_ok there))
        · rename_i least
          simp only [ok.injEq, Prod.mk.injEq] at h
          obtain ⟨rfl, rfl⟩ := h
          exact write_ok id rep idle cut positive next (all least)
    · split at h
      · simp only [bind_ok_iff, ok.injEq, Prod.mk.injEq] at h
        obtain ⟨i, before, event, there, rfl, rfl⟩ := h
        exact write_ok id rep idle cut positive next (cut.last _ _ positive (by have := sub_ok before; simp at this; omega) (index_ok there))
      · rename_i least
        simp only [ok.injEq, Prod.mk.injEq] at h
        obtain ⟨rfl, rfl⟩ := h
        exact write_ok id rep idle cut positive next (all least)

/-- The file of the write is stored. -/
theorem created_ok (rep : Represents value known log process) {file : File} (write : process.write = some file)
    (first : file.first = process.durable + 1) (less : process.durable ≤ file.last) {rest : List Ordered} (pending : process.pending = file.batches ++ rest)
    (bounds : ∀ o ∈ file.batches, o.last ≤ file.last) (follows : Follows file.last rest) (there : ∀ o ∈ file.batches, o ∈ known)
    (h : log_rs.Log.created clone log = ok log') : Represents value known log' (process.created file) ∧ log'.is_replaced = log.is_replaced := by
  have last := rep.write
  rw [write] at last
  simp only [log_rs.Log.created, core.option.Option.take, uncurry_apply_pair] at h
  cases written : log.write with
  | none => simp [written] at last
  | some w =>
    obtain ⟨last', size⟩ := w
    rw [written] at last h
    simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at h
    obtain ⟨n, next, _, names, inserted, _, fewer, _, _, _, _, _, _, rfl⟩ := h
    have next := next_position_ok next
    have last : last'.val = file.last := by simpa using last
    have events : (process.created file).events = process.events := by
      simp [Protocol.Process.created, Protocol.Process.events, pending, Protocol.historyOf_append, Protocol.log_append]
    refine ⟨?_, rfl⟩
    constructor
    · rw [events]; exact rep.events
    · change (log.events.val.filter (file.last < ·.position.val)).map (tag value) = tags (process.pending.drop file.batches.length)
      have narrow : log.events.val.filter (file.last < ·.position.val) =
          (log.events.val.filter (process.durable < ·.position.val)).filter ((fun t => decide (file.last < t.1.2)) ∘ tag value) := by
        rw [List.filter_filter]
        refine List.filter_congr fun event _ => ?_
        simp only [Function.comp_apply, tag, view]
        by_cases later : file.last < event.position.val <;> simp [later]; omega
      rw [narrow, ← List.filter_map, rep.pending, pending, tags_append, List.filter_append, List.drop_left,
        List.filter_eq_nil_iff.2 fun event member => ?_, List.nil_append, List.filter_eq_self.2 fun event member => ?_]
      · obtain ⟨o, held, member, _⟩ := mem_tags.1 member
        have := (Protocol.mem_ordered member).1; have := ((Protocol.follows_bounds follows).2 o held).1
        simp; omega
      · obtain ⟨o, held, member, _⟩ := mem_tags.1 member
        have := (Protocol.mem_ordered member).2; have := bounds o held
        simp; omega
    · intro event member
      obtain ⟨o, held, member⟩ := mem_tags.1 (rep.known event member)
      refine mem_tags.2 ⟨o, ?_, member⟩
      change o ∈ known ++ process.pending.drop file.batches.length
      rw [pending] at held ⊢
      rw [List.drop_left]
      simp only [List.mem_append] at held ⊢
      rcases held with held | held | held
      · exact .inl held
      · exact .inl (there o held)
      · exact .inr held
    · rw [events]; exact rep.current
    · exact rep.position
    · have := rep.last; simp only [after, write] at this; exact this
    · exact last
    · exact rep.compacted
    · intro m member
      rcases ((set_insert_ok position_orders inserted).1 m).1 member with rfl | member
      · exact List.mem_cons.2 (.inl (by rw [next, rep.durable, first]))
      · exact List.mem_cons_of_mem _ (rep.names m member)
    · rfl
    · exact rep.reserved
    · have ⟨_, fewer⟩ := sub_ok fewer
      have size := rep.written _ _ written
      have all := rep.unwritten
      rw [bytes_split log.events.val less, ← last, ← size, last] at all
      exact fewer.trans (by rw [all, Nat.add_sub_cancel_left]; rfl)
    · exact nofun

theorem is_opening_ok {file : log_rs.File V} {result : Bool} (h : log_rs.File.is_opening file = ok result) :
    result = true ↔ file.first = file.last ∧ file.events.val = [] := by
  simp only [log_rs.File.is_opening, bind_ok_iff] at h
  obtain ⟨b, compared, h⟩ := h
  have compared := position_eq_ok compared
  split at h
  · rename_i same
    rw [compared] at same
    simp only [alloc.vec.Vec.is_empty, ok.injEq] at h
    subst h
    have : file.first = file.last := UScalar.eq_of_val_eq (by simpa using same)
    simp [this]
  · rename_i other
    rw [compared] at other
    simp only [ok.injEq] at h; subst h
    simp only [Bool.false_eq_true, false_iff]
    rintro ⟨same, _⟩; simp [same] at other

/-- The name exists. If the file is not an opening, it is that of the process, and otherwise another process has the log. -/
theorem exists_ok {file : log_rs.File V} (h : log_rs.Log.exists clone log file = ok log') :
    log' = { log with is_replaced := true } ∨ log.write ≠ none ∧ ¬ (file.first = file.last ∧ file.events.val = []) ∧ log_rs.Log.created clone log = ok log' := by
  simp only [log_rs.Log.exists] at h
  split at h
  · rename_i some
    simp only [bind_ok_iff] at h
    obtain ⟨b, opening, h⟩ := h
    have opening := is_opening_ok opening
    split at h
    · simp only [ok.injEq] at h; exact .inl h.symm
    · rename_i other
      exact .inr ⟨by simpa [Option.isSome_iff_ne_none] using some, mt opening.2 other, h⟩
  · simp only [ok.injEq] at h; exact .inl h.symm

end Locket.Code
