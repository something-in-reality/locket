import Locket.Code.Refines
import Locket.Code.Returns

/-!
# The functions of the log return
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result ControlFlow locket
open Protocol (Ordered historyOf batchesOf endOf)

variable {V : Type} {value : V → Value} {clone : core.clone.Clone V} {log : log_rs.Log V} {process : Protocol.Process} {known : List Ordered}

/-! ## Constants -/

theorem shift_yields {a : Std.Usize} {k : Std.I32} (positive : 0 ≤ k.val) (less : k.toNat < 32) (fits : a.val * 2 ^ k.toNat < 2 ^ 32) :
    Yields (a <<< k) fun r => r.val = a.val * 2 ^ k.toNat := by
  have bits : 32 ≤ System.Platform.numBits := by rcases System.Platform.numBits_eq with h | h <;> omega
  simp only [HShiftLeft.hShiftLeft, UScalar.shiftLeft_IScalar, UScalar.shiftLeft, ge_iff_le, positive, ite_true]
  rw [ite_eq_left (show k.toNat < UScalarTy.Usize.numBits by rw [UScalarTy.Usize_numBits_eq]; omega)]
  refine yields_ok.2 ?_
  change (BitVec.shiftLeft a.bv k.toNat).toNat = _
  rw [BitVec.shiftLeft_eq, BitVec.toNat_shiftLeft, Nat.shiftLeft_eq, Nat.mod_eq_of_lt]
  · rfl
  · exact Nat.lt_of_lt_of_le fits (Nat.pow_le_pow_right (by omega) bits)

theorem usize_max : 2 ^ 32 - 1 ≤ Usize.max := by
  have := Usize.bounds_eq; simp only [U32.max, U64.max, U32.numBits, U64.numBits, UScalarTy.numBits] at this; omega

theorem write_yields : Yields log_rs.WRITE fun r => r.val = 2 ^ 23 := by rw [log_rs.WRITE]; exact shift_yields (by decide) (by decide) (by decide)
theorem pending_yields : Yields log_rs.PENDING fun r => r.val = 2 ^ 24 := by rw [log_rs.PENDING]; exact shift_yields (by decide) (by decide) (by decide)
theorem part_yields : Yields log_rs.PART fun r => r.val = 2 ^ 26 := by rw [log_rs.PART]; exact shift_yields (by decide) (by decide) (by decide)
theorem compaction_yields : Yields log_rs.COMPACTION fun r => r.val = 2 ^ 26 := by rw [log_rs.COMPACTION]; exact shift_yields (by decide) (by decide) (by decide)
theorem request_yields : Yields log_rs.REQUEST fun r => r.val = 2 ^ 16 := by rw [log_rs.REQUEST]; exact shift_yields (by decide) (by decide) (by decide)

theorem Yields.isOk {α : Type u} {x : Result α} {Q : α → Prop} (h : Yields x Q) : IsOk x := h.imp fun _ => (·.1)

theorem Yields.of {α : Type u} {x : Result α} {Q : α → Prop} (h : Yields x Q) {a : α} (equal : x = ok a) : Q a := by
  obtain ⟨b, h, holds⟩ := h; rw [equal, ok.injEq] at h; exact h ▸ holds

theorem isOk_event : IsOk log_rs.EVENT := by
  rw [log_rs.EVENT]
  refine isOk_bind (shift_yields (by decide) (by decide) (by decide)).isOk fun a first =>
    isOk_bind (shift_yields (by decide) (by decide) (by decide)).isOk fun b second => isOk_add ?_
  have first := (shift_yields (by decide) (by decide) (by decide)).of first
  have second := (shift_yields (by decide) (by decide) (by decide)).of second
  have := usize_max
  rw [first, second, UScalar.max_USize_eq]
  exact Nat.le_trans (by decide) this

theorem mul_yields {a b : Std.U64} (fits : a.val * b.val ≤ U64.max) : Yields (a * b) fun r => r.val = a.val * b.val := by
  have := UScalar.mul_spec (x := a) (y := b) (by simpa using fits)
  obtain ⟨r, h⟩ := isOk_spec this
  exact ⟨r, h, by rw [h] at this; simpa using this⟩

theorem burst_yields : Yields log_rs.WRITE_BURST fun r => r.val = 60000 := by
  rw [log_rs.WRITE_BURST, log_rs.WRITE_INTERVAL]; exact mul_yields (by scalar_tac)
theorem look_yields : Yields log_rs.LOOK fun r => r.val = 60000 := by rw [log_rs.LOOK]; exact mul_yields (by scalar_tac)

theorem day_yields : Yields log_rs.DAY fun r => r.val = 86400000 := by
  rw [log_rs.DAY]
  have ⟨a, h, first⟩ := mul_yields (a := 24#u64) (b := 60#u64) (by scalar_tac)
  have ⟨b, h', second⟩ := mul_yields (a := a) (b := 60#u64) (by rw [first]; scalar_tac)
  have ⟨c, h'', third⟩ := mul_yields (a := b) (b := 1000#u64) (by rw [second, first]; scalar_tac)
  exact ⟨c, bind_ok_iff.2 ⟨a, h, bind_ok_iff.2 ⟨b, h', h''⟩⟩, third.trans (by rw [second, first]; rfl)⟩

theorem isOk_retention : IsOk log_rs.RETENTION := by
  rw [log_rs.RETENTION]
  exact isOk_bind day_yields.isOk fun a day => (mul_yields (by rw [day_yields.of day]; scalar_tac)).isOk

/-! ## Iterators -/

theorem isOk_next_owned {T : Type} (iter : alloc.vec.into_iter.IntoIter T) : IsOk (alloc.vec.into_iter.IteratorIntoIter.next iter) := by
  unfold alloc.vec.into_iter.IteratorIntoIter.next; split <;> simp

theorem next_owned_nil {T : Type} {iter : alloc.vec.into_iter.IntoIter T} (h : alloc.vec.Vec.val iter = []) :
    ∃ iter', alloc.vec.into_iter.IteratorIntoIter.next iter = ok (none, iter') := by
  obtain ⟨⟨o, iter'⟩, called⟩ := isOk_next_owned iter
  have ⟨head, _⟩ := next_owned_ok called
  rw [h] at head; exact ⟨iter', by rw [called, head]; rfl⟩

theorem next_owned_cons {T : Type} {iter : alloc.vec.into_iter.IntoIter T} {a : T} {l : List T} (h : alloc.vec.Vec.val iter = a :: l) :
    ∃ iter', alloc.vec.into_iter.IteratorIntoIter.next iter = ok (some a, iter') ∧ alloc.vec.Vec.val iter' = l := by
  obtain ⟨⟨o, iter'⟩, called⟩ := isOk_next_owned iter
  have ⟨head, tail⟩ := next_owned_ok called
  rw [h] at head tail; exact ⟨iter', by rw [called, head]; rfl, tail⟩

/-- A loop over the elements of a slice that returns after each of them. -/
macro "returns_each" iter:term "with" body:ident : tactic => `(tactic| (
  cases remaining : rest $iter with
  | nil => obtain ⟨iter', called⟩ := next_nil remaining; simp [$body:ident, called, Next]
  | cons a l =>
    obtain ⟨iter', called, tail⟩ := next_cons remaining
    simp only [$body:ident, called, bind_ok, uncurry_apply_pair]
    yields
    all_goals simp [Next, tail]))

/-! ## Reading -/

theorem isOk_range_from {T : Type} {v : alloc.vec.Vec T} {i : Std.Usize} (less : i.val ≤ v.val.length) :
    IsOk (alloc.vec.Vec.index (core.slice.index.SliceIndexRangeFromUsizeSlice T) v { start := i }) := by
  simp only [alloc.vec.Vec.index, core.slice.index.SliceIndexRangeFromUsizeSlice.index]
  split
  · simp
  · rename_i h; exact absurd less h

theorem isOk_range_to {T : Type} {v : alloc.vec.Vec T} {i : Std.Usize} (less : i.val ≤ v.val.length) :
    IsOk (alloc.vec.Vec.index (core.slice.index.SliceIndexRangeToUsizeSlice T) v { «end» := i }) := by
  simp only [alloc.vec.Vec.index, core.slice.index.SliceIndexRangeToUsizeSlice.index]
  split
  · simp
  · rename_i h; exact absurd less h

theorem isOk_range {T : Type} {v : alloc.vec.Vec T} {i j : Std.Usize} (order : i.val ≤ j.val) (less : j.val ≤ v.val.length) :
    IsOk (alloc.vec.Vec.index (core.slice.index.SliceIndexRangeUsizeSlice T) v { start := i, «end» := j }) := by
  simp only [alloc.vec.Vec.index, core.slice.index.SliceIndexRangeUsizeSlice.index]
  split
  · simp
  · rename_i h; exact absurd ⟨order, less⟩ h

theorem isOk_position_le (a b : key_rs.Position) : IsOk (core.cmp.PartialOrd.le.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition a b) := by
  simp [core.cmp.PartialOrd.le.trait_default, core.cmp.PartialOrd.le.default, core.cmp.PartialOrd.le_body,
    key_rs.Position.Insts.CoreCmpPartialOrdPosition.partial_cmp, key_rs.Position.Insts.CoreCmpOrd.cmp]

theorem isOk_position_eq (a b : key_rs.Position) : IsOk (key_rs.Position.Insts.CoreCmpPartialEqPosition.eq a b) := ⟨_, rfl⟩

theorem isOk_following_index (log : log_rs.Log V) (position : key_rs.Position) : IsOk (log_rs.Log.following_index log position) := by
  simp only [log_rs.Log.following_index, core.slice.Slice.partition_point]
  refine isOk_bind (isOk_mapM (fun a => ?_) _) fun results mapped => ?_
  · simp only [log_rs.Log.following_index.closure.Insts.CoreOpsFunctionFnMutTupleShared2OrderedBool.call_mut]
    exact isOk_bind (isOk_bind (isOk_position_le _ _) fun _ _ => by simp) fun _ _ => ⟨_, rfl⟩
  · split
    · simp
    · split
      · simp
      · rename_i more
        refine absurd ?_ more
        have := (List.takeWhile_prefix (p := id) (l := results)).length_le
        have same : results.length = log.events.val.length := by
          have all : ∀ {T U : Type} {f : T → Result U} (l : List T) {r}, l.mapM f = ok r → r.length = l.length := by
            intro T U f l
            induction l with
            | nil => intro r h; simp [pure_tc_eq] at h; simp [← h]
            | cons a l ih =>
              intro r h
              simp only [List.mapM_cons, bind_tc_eq, pure_tc_eq, bind_ok_iff, ok.injEq] at h
              obtain ⟨_, _, _, more, rfl⟩ := h
              simp [ih more]
          exact (all _ mapped).trans (by rw [deref_ok])
        have := length_le log.events; omega

theorem following_index_le {position : key_rs.Position} {i : Std.Usize} (h : log_rs.Log.following_index log position = ok i) (sorted : IsSorted log.events.val) :
    i.val = (log.events.val.filter (·.position.val ≤ position.val)).length := by
  have equal := partition_point_ok h (·.position.val ≤ position.val) (fun a r h => ?_) ?_
  · rw [deref_ok] at equal; rw [equal, (takeWhile_eq_filter sorted position.val).1]
  · simp only [log_rs.Log.following_index.closure.Insts.CoreOpsFunctionFnMutTupleShared2OrderedBool.call_mut, bind_ok_iff, ok.injEq] at h
    obtain ⟨b, compared, h⟩ := h
    subst h; exact position_compares.2.1 compared
  · rw [deref_ok]
    refine List.Pairwise.imp (fun less => ?_) sorted
    simp; omega

theorem isOk_starts_with_any (key : key_rs.Key) (prefixes : Slice key_rs.Key) : IsOk (log_rs.starts_with_any key prefixes) := by
  simp only [log_rs.starts_with_any]
  refine isOk_bind ⟨_, rfl⟩ fun iter _ => isOk_loop' (fun _ => True) (fun iter => (rest iter).length) trivial fun iter _ => ?_
  returns_each iter with log_rs.starts_with_any_loop.body

theorem isOk_publishes (batch : log_rs.Batch V) (key : key_rs.Key) : IsOk (log_rs.publishes batch key) := by
  simp only [log_rs.publishes]
  refine isOk_bind ⟨_, rfl⟩ fun iter _ => isOk_loop' (fun _ => True) (fun iter => (rest iter).length) trivial fun iter _ => ?_
  returns_each iter with log_rs.publishes_loop.body

theorem isOk_missing_blob (blobs : Slice (Array Std.U8 32#usize)) : IsOk (log_rs.Log.missing_blob clone log blobs) := by
  simp only [log_rs.Log.missing_blob]
  refine isOk_bind ⟨_, rfl⟩ fun iter _ => isOk_loop' (fun _ => True) (fun iter => (rest iter).length) trivial fun iter _ => ?_
  returns_each iter with log_rs.Log.missing_blob_loop.body

theorem isOk_ordered_clone (clones : ClonesOk clone) : ClonesOk (log_rs.Ordered.Insts.CoreCloneClone clone) := fun event => by
  have blob : ClonesOk (core.clone.CloneArray 32#usize core.clone.CloneU8) := fun a => isOk_spec (core.array.CloneArray.clone_spec core.clone.CloneU8 a fun _ _ => rfl)
  have positions : ClonesOk key_rs.Position.Insts.CoreCloneClone := fun _ => ⟨_, rfl⟩
  simp only [log_rs.Ordered.Insts.CoreCloneClone.clone, log_rs.Event.Insts.CoreCloneClone.clone, lift]
  refine isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ?_ fun _ _ => by simp
  exact isOk_bind (isOk_key_clone _) fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind (isOk_vec_clone positions _) fun _ _ =>
    isOk_bind (isOk_vec_clone blob _) fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind (clones _) fun _ _ => by simp

theorem isOk_conflicts (sorted : IsSorted log.events.val) (batch : log_rs.Batch V) : IsOk (log_rs.Log.conflicts clone log batch) := by
  simp only [log_rs.Log.conflicts]
  refine isOk_bind (isOk_following_index _ _) fun i index => isOk_bind (isOk_range_from ?_) fun _ _ => isOk_bind ⟨_, rfl⟩ fun iter _ =>
    isOk_loop' (fun _ => True) (fun iter => (rest iter).length) trivial fun iter _ => ?_
  · rw [following_index_le index sorted]; exact List.length_filter_le _ _
  · have starts := isOk_starts_with_any; have publishes := @isOk_publishes V
    cases remaining : rest iter with
    | nil => obtain ⟨iter', called⟩ := next_nil remaining; simp [log_rs.Log.conflicts_loop.body, called, Next]
    | cons a l =>
      obtain ⟨iter', called, tail⟩ := next_cons remaining
      simp only [log_rs.Log.conflicts_loop.body, called, bind_ok, uncurry_apply_pair]
      refine yields_bind (starts _ _) fun _ _ => ?_
      split
      · simp [Next]
      · refine yields_bind (publishes _ _) fun _ _ => ?_
        split <;> simp [Next, tail]

theorem isOk_following (clones : ClonesOk clone) (sorted : IsSorted log.events.val) (prefixes : Slice key_rs.Key) (after : key_rs.Position) :
    IsOk (log_rs.Log.following clone log prefixes after) := by
  simp only [log_rs.Log.following]
  refine isOk_bind (isOk_following_index _ _) fun i index => isOk_bind (isOk_range_from ?_) fun s range => isOk_bind ⟨_, rfl⟩ fun iter started =>
    isOk_bind ?_ fun _ _ => ⟨_, rfl⟩
  · rw [following_index_le index sorted]; exact List.length_filter_le _ _
  refine isOk_over (fun l events => events.val.length + l.length ≤ Usize.max) ?_ (fun iter iter' events called _ => ?_) fun iter iter' events a l called less => ?_
  · rw [iter_ok started]; simp [alloc.vec.Vec.new]
  · simp [log_rs.Log.following_loop.body, called, Next]
  · simp only [List.length_cons] at less
    simp only [log_rs.Log.following_loop.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_starts_with_any _ _) fun _ _ => ?_
    split
    · refine yields_bind (isOk_ordered_clone clones _) fun _ _ => yields_bind (isOk_push _ (by omega)) fun _ pushed => ?_
      split
      · simp [Next]
      · refine yields_ok.2 ⟨rfl, ?_⟩; rw [push_ok pushed]; simp; omega
    · exact yields_ok.2 ⟨rfl, by dsimp only; omega⟩

theorem isOk_add_current (p : key_rs.Key) (positions) : IsOk (log_rs.Log.add_current clone log p positions) := by
  simp only [log_rs.Log.add_current]
  refine isOk_bind (isOk_key_clone _) fun k _ => isOk_bind (isOk_map_range _ _) fun iter _ => ?_
  refine isOk_loop' (fun _ => True) (fun s => s.1.entries.length) trivial fun (iter, positions) _ => ?_
  simp only [log_rs.Log.add_current_loop.body, alloc.collections.btree.map.Range.Insts.CoreIterTraitsIteratorIteratorPairSharedAKSharedAV.next, bind_ok,
    uncurry_apply_pair]
  cases remaining : iter.entries with
  | nil => simp [Next]
  | cons entry l =>
    simp only [List.head?_cons, List.tail_cons]
    yields
    all_goals simp [Next]

theorem isOk_current (clones : ClonesOk clone) (sorted : IsSorted log.events.val) (isIndex : IsIndex log.current.entries (viewLog value log.events.val))
    (prefixes : Slice key_rs.Key) : IsOk (log_rs.Log.impl.current clone log prefixes) := by
  let Held (positions : alloc.collections.btree.set.BTreeSet key_rs.Position alloc.alloc.Global) : Prop :=
    (∀ n ∈ positions.elements, ∃ event ∈ log.events.val, event.position = n) ∧ positions.elements.Pairwise (·.val < ·.val)
  simp only [log_rs.Log.impl.current]
  refine isOk_bind ⟨_, rfl⟩ fun positions none => isOk_bind ⟨_, rfl⟩ fun iter _ => ?_
  cases Result.ok_injective none
  have added : Yields (log_rs.Log.impl.current_loop0 clone iter log ⟨[]⟩) Held := by
    have returns : IsOk (log_rs.Log.impl.current_loop0 clone iter log ⟨[]⟩) := by
      refine isOk_loop' (fun _ => True) (fun s => (rest s.1).length) trivial fun (iter, positions) _ => ?_
      cases remaining : rest iter with
      | nil => obtain ⟨iter', called⟩ := next_nil remaining; simp [log_rs.Log.impl.current_loop0.body, called, Next]
      | cons a l =>
        obtain ⟨iter', called, tail⟩ := next_cons remaining
        simp only [log_rs.Log.impl.current_loop0.body, called, bind_ok, uncurry_apply_pair]
        exact yields_bind (isOk_add_current _ _) fun _ _ => yields_ok.2 (by simp [Next, tail])
    obtain ⟨positions, h⟩ := returns
    refine ⟨positions, h, loop_rule h (fun s => Held s.2) Held (fun s => (rest s.1).length) ⟨by simp, by simp⟩ fun (iter, positions) x held step => ?_⟩
    simp only [log_rs.Log.impl.current_loop0.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨o, next, called, step⟩ := step
    have ⟨head, tail⟩ := next_ok called
    cases remaining : rest iter with
    | nil =>
      rw [remaining] at head; subst head
      simp only [List.head?_nil, ok.injEq] at step
      subst step; exact held
    | cons p l =>
      rw [remaining] at head tail; subst head
      simp only [List.head?_cons, bind_ok_iff, ok.injEq] at step
      obtain ⟨positions', added, rfl⟩ := step
      have ⟨mem, order⟩ := add_current_ok isIndex.1 added
      refine ⟨⟨fun n member => ?_, order held.2⟩, by simp [tail]⟩
      rcases (mem n).1 member with old | ⟨key, entry, _⟩
      · exact held.1 n old
      · obtain ⟨v, current⟩ := (isIndex.2 key n).1 entry
        obtain ⟨event, there, same, _⟩ := mem_current_key current
        exact ⟨event, there, UScalar.eq_of_val_eq same⟩
  obtain ⟨positions, h, held, order⟩ := added
  refine isOk_bind ⟨_, h⟩ fun positions' h' => isOk_bind ⟨_, rfl⟩ fun iter started => isOk_bind ?_ fun _ _ => ⟨_, rfl⟩
  cases Result.ok_injective (h.symm.trans h'); cases Result.ok_injective started
  have few : positions.elements.length ≤ Usize.max := by
    have nodup : positions.elements.Nodup := List.Pairwise.imp (fun less equal => by subst equal; exact Nat.lt_irrefl _ less) order
    have := (nodup.subperm (l₂ := log.events.val.map (·.position)) fun n member => by
      obtain ⟨event, there, rfl⟩ := held n member; exact List.mem_map_of_mem there).length_le
    rw [List.length_map] at this; exact this.trans (length_le _)
  refine isOk_loop' (fun (iter, events) => (∀ n ∈ iter.elements, ∃ event ∈ log.events.val, event.position = n) ∧
    events.val.length + iter.elements.length ≤ Usize.max) (fun s => s.1.elements.length) ⟨held, by simpa [alloc.vec.Vec.new] using few⟩
    fun (iter, events) ⟨held, less⟩ => ?_
  simp only [log_rs.Log.impl.current_loop1.body, alloc.collections.btree.set.IntoIter.Insts.CoreIterTraitsIteratorIterator.next, bind_ok, uncurry_apply_pair]
  cases remaining : iter.elements with
  | nil => simp [Next]
  | cons n l =>
    rw [remaining] at held less
    simp only [List.length_cons] at less
    simp only [List.head?_cons, List.tail_cons]
    obtain ⟨event, there, same⟩ := held n (by simp)
    refine yields_bind (isOk_following_index _ _) fun i index => ?_
    have place := following_index_le index sorted
    have positive : 0 < i.val := by
      rw [place]; exact List.length_pos_of_mem (List.mem_filter.2 ⟨there, by simp [same]⟩)
    have most : i.val ≤ log.events.val.length := by rw [place]; exact List.length_filter_le _ _
    refine yields_bind (isOk_sub (show (1#usize : Std.Usize).val ≤ _ from positive)) fun j before => ?_
    have := (sub_ok before).2
    refine yields_bind (isOk_index (by simp at this; omega)) fun _ _ => yields_bind (isOk_ordered_clone clones _) fun _ _ =>
      yields_bind (isOk_push _ (by omega)) fun _ pushed => yields_ok.2 ⟨⟨fun n member => held n (by simp [member]), ?_⟩, by simp⟩
    rw [push_ok pushed]; simp; omega

/-! ## Retention -/

theorem isOk_unused_blobs (time : Std.U64) : IsOk (log_rs.Log.unused_blobs clone log time) := by
  simp only [log_rs.Log.unused_blobs]
  refine isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ?_ fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => ?_
  · refine isOk_loop' (fun _ => True) (fun s => s.1.entries.length) trivial fun (iter, blobs) _ => ?_
    simp only [log_rs.Log.unused_blobs_loop0.body, alloc.collections.btree.map.Iter.Insts.CoreIterTraitsIteratorIteratorPairSharedAKSharedAV.next, bind_ok,
      uncurry_apply_pair]
    cases remaining : iter.entries with
    | nil => simp [Next]
    | cons entry l =>
      simp only [List.head?_cons, List.tail_cons]
      refine yields_bind isOk_retention fun _ _ => ?_
      yields
      all_goals simp [Next]
  · refine isOk_loop' (fun _ => True) (fun s => (rest s.1).length) trivial fun (iter, blobs) _ => ?_
    cases remaining : rest iter with
    | nil => obtain ⟨iter', called⟩ := next_nil remaining; simp [log_rs.Log.unused_blobs_loop1.body, called, Next]
    | cons a l =>
      obtain ⟨iter', called, tail⟩ := next_cons remaining
      simp only [log_rs.Log.unused_blobs_loop1.body, called, bind_ok, uncurry_apply_pair]
      refine yields_bind ⟨_, rfl⟩ fun _ _ => yields_bind ?_ fun _ _ => yields_ok.2 (by simp [Next, tail])
      refine isOk_loop' (fun _ => True) (fun s => (rest s.1).length) trivial fun (iter, blobs) _ => ?_
      returns_each iter with log_rs.Log.unused_blobs_loop1_loop0.body

theorem isOk_needed (iter : core.slice.iter.Iter key_rs.Position) (needed) : IsOk (log_rs.Log.expired_loop0_loop0 iter needed) := by
  refine isOk_loop' (fun _ => True) (fun s => (rest s.1).length) trivial fun (iter, needed) _ => ?_
  returns_each iter with log_rs.Log.expired_loop0_loop0.body

theorem isOk_expired (sorted : IsSorted log.events.val) (time : Std.U64) (last : key_rs.Position) : IsOk (log_rs.Log.expired clone log time last) := by
  simp only [log_rs.Log.expired]
  refine isOk_bind isOk_retention fun _ _ => isOk_bind ⟨_, rfl⟩ fun start _ => isOk_bind (isOk_following_index _ _) fun count index =>
    isOk_bind ⟨_, rfl⟩ fun needed _ => isOk_bind ⟨_, rfl⟩ fun next _ => ?_
  have most : count.val ≤ log.events.val.length := by rw [following_index_le index sorted]; exact List.length_filter_le _ _
  refine isOk_bind ?_ fun (log', needed') found => ?_
  · refine isOk_loop' (fun s => s.2.2.val ≤ log.events.val.length) (fun s => s.2.2.val) most fun (needed, next, index) most => ?_
    dsimp only at most
    simp only [log_rs.Log.expired_loop0.body]
    split
    · rename_i positive
      have positive : 0 < index.val := by simpa using positive
      refine yields_bind (isOk_sub (show (1#usize : Std.Usize).val ≤ _ from positive)) fun j before => ?_
      have before : j.val = index.val - 1 := by simpa using (sub_ok before).2
      have kept : j.val ≤ log.events.val.length ∧ j.val < index.val := by omega
      refine yields_bind (isOk_index (by omega)) fun o _ => yields_bind (isOk_key_clone _) fun _ _ =>
        yields_bind (isOk_map_insert cmpOk_key _ _ _) fun (_, _) _ => yields_bind ⟨_, rfl⟩ fun _ _ => ?_
      have insert : ∀ n set, IsOk (alloc.collections.btree.set.BTreeSet.insert alloc.alloc.Global.Insts.CoreAllocAllocatorClone
        key_rs.Position.Insts.CoreCmpOrd set n) := fun _ _ => isOk_set_insert cmpOk_position _ _
      split
      · split
        · split
          · exact yields_bind (insert _ _) fun (_, _) _ => yields_bind ⟨_, rfl⟩ fun _ _ => yields_bind (isOk_needed _ _) fun _ _ => yields_ok.2 kept
          · exact yields_ok.2 kept
        · exact yields_bind (insert _ _) fun (_, _) _ => yields_bind ⟨_, rfl⟩ fun _ _ => yields_bind (isOk_needed _ _) fun _ _ => yields_ok.2 kept
      · exact yields_ok.2 kept
    · simp [Next]
  · have same : log' = log := by
      refine loop_rule found (fun _ => True) (fun r => r.1 = log) (fun s => s.2.2.val) trivial fun (needed, next, index) x _ step => ?_
      simp only [log_rs.Log.expired_loop0.body] at step
      split at step
      · rename_i positive
        have positive : 0 < index.val := by simpa using positive
        simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
        obtain ⟨j, before, _, _, _, _, _, _, _, _, _, step⟩ := step
        have before : j.val = index.val - 1 := by simpa using (sub_ok before).2
        have less : j.val < index.val := by omega
        repeat' split at step
        all_goals
          simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
          first
          | (subst step; exact ⟨trivial, less⟩)
          | (obtain ⟨_, _, _, _, _, _, _, rfl⟩ := step; exact ⟨trivial, less⟩)
      · simp only [ok.injEq] at step; subst step; rfl
    subst same
    simp only [uncurry_apply_pair]
    refine isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind (isOk_range_to most) fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => ?_
    refine isOk_loop' (fun _ => True) (fun s => (rest s.1).length) trivial fun (iter, expired, keys) _ => ?_
    returns_each iter with log_rs.Log.expired_loop1.body

theorem isOk_has_expired (sorted : IsSorted log.events.val) (now : Std.U64) : IsOk (log_rs.Log.has_expired clone log now) := by
  simp only [log_rs.Log.has_expired]
  refine isOk_bind day_yields.isOk fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind (isOk_expired sorted _ _) fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => ?_
  split
  · exact isOk_bind (isOk_unused_blobs _) fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => ⟨_, rfl⟩
  · simp

theorem isOk_compacted (now : Std.U64) : IsOk (log_rs.Log.impl.compacted clone log now) := by
  have forget : ∀ iter bm, IsOk (log_rs.Log.impl.compacted_loop0 iter bm) := fun iter bm => by
    refine isOk_loop' (fun _ => True) (fun s => s.1.elements.length) trivial fun (iter, blobs) _ => ?_
    simp only [log_rs.Log.impl.compacted_loop0.body, alloc.collections.btree.set.Iter.Insts.CoreIterTraitsIteratorIteratorSharedAT.next, bind_ok,
      uncurry_apply_pair]
    cases remaining : iter.elements with
    | nil => simp [Next]
    | cons blob l =>
      simp only [List.head?_cons, List.tail_cons]
      yields
      simp [Next]
  simp only [log_rs.Log.impl.compacted]
  refine isOk_bind ⟨_, rfl⟩ fun _ _ => ?_
  cases reservation : log.compaction with
  | none =>
    simp only [core.option.Option.take, uncurry_apply_pair]
    exact isOk_bind (isOk_unused_blobs _) fun _ _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind (forget _ _) fun _ _ => ⟨_, rfl⟩
  | some r =>
    obtain ⟨start, last, time⟩ := r
    simp only [core.option.Option.take, uncurry_apply_pair]
    refine isOk_bind (isOk_bind ⟨_, rfl⟩ fun _ _ => ⟨_, rfl⟩) fun (_, _) _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ?_ fun (_, _) _ => isOk_bind (isOk_unused_blobs _) fun _ _ =>
      isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind (forget _ _) fun _ _ => ⟨_, rfl⟩
    refine isOk_loop' (fun _ => True) (fun s => s.1.elements.length) trivial fun (iter, kept, gone) _ => ?_
    simp only [log_rs.Log.impl.compacted_loop1.body, alloc.collections.btree.set.IntoIter.Insts.CoreIterTraitsIteratorIterator.next, bind_ok,
      uncurry_apply_pair]
    cases remaining : iter.elements with
    | nil => simp [Next]
    | cons n l =>
      simp only [List.head?_cons, List.tail_cons]
      yields
      all_goals simp [Next]

/-! ## Limits -/

/-- The size of the events of a batch. -/
def batchBytes (events : List (log_rs.Event V)) : Nat := (events.map (·.size.val)).sum

/-- The numbers of a log are smaller than the largest ones, also after `more` is appended:
* A position is a `u64`.
* `events` and the sizes are `usize`. The sizes are those of the events in the memory, and of the files that a compaction replaces. -/
structure Fits (log : log_rs.Log V) (more : List (log_rs.Event V)) : Prop where
  positions : log.position.val + more.length < 2 ^ 63
  events : log.events.val.length + more.length < Usize.max
  bytes : bytes log.events.val + batchBytes more + log.written.val + log.compacted.val + 2 ^ 27 ≤ Usize.max

theorem u64_max : U64.max = 2 ^ 64 - 1 := by simp [U64.max, U64.numBits]

theorem isOk_add_u64 {a b : Std.U64} (fits : a.val + b.val < 2 ^ 64) : IsOk (a + b) :=
  isOk_add (by rw [UScalar.max_UScalarTy_U64_eq, u64_max]; omega)

theorem isOk_add_usize {a b : Std.Usize} (fits : a.val + b.val ≤ Usize.max) : IsOk (a + b) := isOk_add (by rw [UScalar.max_USize_eq]; exact fits)

theorem isOk_next_position {p : key_rs.Position} (fits : p.val + 1 < 2 ^ 64) : IsOk (key_rs.Position.next p) := by
  simp only [key_rs.Position.next]; exact isOk_bind (isOk_add_u64 fits) fun _ _ => by simp

/-! ## Appending -/

theorem isOk_log_push (event : log_rs.Ordered V) (less : log.events.val.length < Usize.max) : IsOk (log_rs.Log.push log event) := by
  simp only [log_rs.Log.push]
  refine isOk_bind ?_ fun _ _ => isOk_bind (isOk_push _ less) fun _ _ => by simp
  split
  · exact isOk_bind (isOk_map_remove cmpOk_key (fun _ => ⟨_, rfl⟩) _ _) fun _ _ => ⟨_, rfl⟩
  · exact isOk_bind (isOk_key_clone _) fun _ _ => isOk_bind (isOk_map_insert cmpOk_key _ _ _) fun _ _ => ⟨_, rfl⟩

theorem isOk_size (batch : log_rs.Batch V) (fits : batchBytes batch.events.val ≤ Usize.max) : IsOk (log_rs.Log.size clone log batch) := by
  simp only [log_rs.Log.size]
  refine isOk_bind ⟨_, rfl⟩ fun iter started => ?_
  refine isOk_over (fun l size => size.val + batchBytes l ≤ Usize.max) ?_ (fun iter iter' size called _ => ?_) fun iter iter' size a l called less => ?_
  · rw [iter_vec_ok started]; simpa using fits
  · simp [log_rs.Log.size_loop.body, called, Next]
  · simp only [batchBytes, List.map_cons, List.sum_cons] at less
    simp only [log_rs.Log.size_loop.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_add_usize (by omega)) fun _ added => yields_bind isOk_event fun _ _ => ?_
    have added := add_ok added
    split
    · exact yields_bind (isOk_key_clone _) fun _ _ => by simp [Next]
    · refine yields_bind write_yields.isOk fun _ _ => ?_
      split
      · exact yields_bind (isOk_key_clone _) fun _ _ => by simp [Next]
      · refine yields_bind (isOk_missing_blob _) fun o _ => ?_
        cases o with
        | none => exact yields_ok.2 ⟨rfl, by simp only [batchBytes]; omega⟩
        | some => simp [Next]

theorem isOk_append (sorted : IsSorted log.events.val) (batch : log_rs.Batch V) (time now : Std.U64) (fits : Fits log batch.events.val)
    (pending : log.pending.val ≤ bytes log.events.val) (soon : now.val < 2 ^ 63) : IsOk (log_rs.Log.append clone log batch time now) := by
  have ⟨positions, events, sizes⟩ := fits
  simp only [log_rs.Log.append]
  refine isOk_bind (isOk_following_index _ _) fun i index => isOk_bind (isOk_range_from ?_) fun _ _ => isOk_bind ⟨_, rfl⟩ fun iter _ => isOk_bind ?_ fun o _ => ?_
  · rw [following_index_le index sorted]; exact List.length_filter_le _ _
  · refine isOk_loop' (fun _ => True) (fun s => (rest s.1).length) trivial fun (iter, found) _ => ?_
    returns_each iter with log_rs.Log.append_loop0.body
  cases o with
  | some => simp
  | none =>
    refine isOk_bind (isOk_position_lt _ _) fun _ _ => ?_
    split
    · simp
    refine isOk_bind (isOk_conflicts sorted _) fun _ _ => ?_
    split
    · simp
    refine isOk_bind (isOk_size batch (by omega)) fun r sized => isOk_bind (by cases r <;> exact ⟨_, rfl⟩) fun flow branch => ?_
    cases r with
    | Err e =>
      cases Result.ok_injective branch
      exact isOk_bind (isOk_bind ⟨_, rfl⟩ fun _ _ => ⟨_, rfl⟩) fun _ _ => by simp
    | Ok size =>
      cases Result.ok_injective branch
      have sized : size.val = batchBytes batch.events.val := size_ok sized
      refine isOk_bind (isOk_position_eq _ _) fun _ _ => isOk_bind ?_ fun ready _ => isOk_bind (isOk_add_usize (by omega)) fun total _ =>
        isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ⟨_, rfl⟩ fun iter started => isOk_bind ?_ fun _ _ => by simp
      · split
        · exact isOk_add_u64 (by rw [log_rs.WRITE_DELAY]; simp; omega)
        · simp
      cases Result.ok_injective started
      refine isOk_loop' (fun (iter, log) => log.position.val + (alloc.vec.Vec.val iter).length < 2 ^ 63 ∧ log.events.val.length + (alloc.vec.Vec.val iter).length < Usize.max)
        (fun s => (alloc.vec.Vec.val s.1).length) ⟨positions, events⟩ fun (iter, log) ⟨positions, events⟩ => ?_
      cases remaining : alloc.vec.Vec.val iter with
      | nil => obtain ⟨iter', called⟩ := next_owned_nil remaining; simp [log_rs.Log.append_loop1.body, called, Next]
      | cons a l =>
        obtain ⟨iter', called, tail⟩ := next_owned_cons remaining
        simp only [remaining, List.length_cons] at positions events
        simp only [log_rs.Log.append_loop1.body, called, bind_ok, uncurry_apply_pair]
        refine yields_bind (isOk_next_position (by omega)) fun position next => yields_bind (isOk_log_push _ (by dsimp only; omega)) fun log' pushed => yields_ok.2 ?_
        have next := next_position_ok next
        obtain ⟨events', current', rfl, same, _⟩ := push_event_ok (value := fun _ : V => .start) pushed
        refine ⟨⟨?_, ?_⟩, by simp [tail]⟩
        · simp only [tail]; omega
        · simp only [tail, same, List.length_append, List.length_singleton]; omega

/-! ## Files that were written -/

theorem isOk_file_size (file : log_rs.File V) (fits : bytes file.events.val ≤ Usize.max) : IsOk (log_rs.File.size file) := by
  simp only [log_rs.File.size]
  refine isOk_bind ⟨_, rfl⟩ fun iter started => ?_
  refine isOk_over (fun l size => size.val + bytes l ≤ Usize.max) ?_ (fun iter iter' size called _ => ?_) fun iter iter' size a l called less => ?_
  · rw [iter_vec_ok started]; simpa using fits
  · simp [log_rs.File.size_loop.body, called, Next]
  · simp only [bytes, List.map_cons, List.sum_cons] at less
    simp only [log_rs.File.size_loop.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_add_usize (by omega)) fun _ added => yields_ok.2 ⟨rfl, ?_⟩
    have added := add_ok added
    simp only [bytes]; omega

theorem file_size_ok {file : log_rs.File V} {size : Std.Usize} (h : log_rs.File.size file = ok size) : size.val = bytes file.events.val := by
  simp only [log_rs.File.size, bind_ok_iff] at h
  obtain ⟨iter, started, h⟩ := h
  rw [← iter_vec_ok started]
  refine loop_rule h (fun (iter', size) => size.val + bytes (rest iter') = bytes (rest iter)) (fun size => size.val = bytes (rest iter)) (fun s => (rest s.1).length)
    (by simp) fun (iter', size) x same step => ?_
  simp only [log_rs.File.size_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_ok called
  cases remaining : rest iter' with
  | nil =>
    rw [remaining] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step; subst step
    simpa [remaining, bytes] using same
  | cons event l =>
    rw [remaining] at head tail; subst head
    simp only [remaining, bytes, List.map_cons, List.sum_cons] at same
    simp only [List.head?_cons, bind_ok_iff, ok.injEq] at step
    obtain ⟨_, added, rfl⟩ := step
    have added := add_ok added
    refine ⟨?_, by simp [tail]⟩
    simp only [bytes, tail, List.tail_cons] at same ⊢; omega

theorem isOk_is_opening (file : log_rs.File V) : IsOk (log_rs.File.is_opening file) := by
  simp only [log_rs.File.is_opening]
  refine isOk_bind (isOk_position_eq _ _) fun _ _ => ?_
  split
  · exact ⟨_, rfl⟩
  · simp

theorem isOk_created (fits : Fits log []) (durable : log.durable.val ≤ log.position.val) (written : ∀ last size, log.write = some (last, size) →
    size.val ≤ log.pending.val ∧ size.val ≤ bytes log.events.val) : IsOk (log_rs.Log.created clone log) := by
  have ⟨positions, _, sizes⟩ := fits
  simp only [log_rs.Log.created]
  cases write : log.write with
  | none => simp [core.option.Option.take]
  | some w =>
    obtain ⟨last, size⟩ := w
    have ⟨less, less'⟩ := written _ _ write
    simp only [core.option.Option.take, uncurry_apply_pair]
    simp only [List.length_nil, Nat.add_zero] at positions
    refine isOk_bind (isOk_next_position (by omega)) fun _ _ => isOk_bind (isOk_set_insert cmpOk_position _ _) fun (_, _) _ => isOk_bind (isOk_sub less) fun _ _ =>
      isOk_bind request_yields.isOk fun _ request => isOk_bind (isOk_add_usize ?_) fun _ added => isOk_bind (isOk_add_usize ?_) fun _ _ => ⟨_, rfl⟩
    all_goals
      have request : _ = 2 ^ 16 := request_yields.of request
    · omega
    · have := add_ok added; omega

theorem isOk_exists (file : log_rs.File V) (created : IsOk (log_rs.Log.created clone log)) : IsOk (log_rs.Log.exists clone log file) := by
  simp only [log_rs.Log.exists]
  split
  · refine isOk_bind (isOk_is_opening _) fun _ _ => ?_
    split
    · simp
    · exact created
  · simp

theorem bytes_drop_le (events : List (log_rs.Ordered V)) (i n : Nat) : bytes ((events.drop i).take n) ≤ bytes events := by
  have : bytes events = bytes (events.take i) + (bytes ((events.drop i).take n) + bytes ((events.drop i).drop n)) := by
    rw [← bytes_append, ← bytes_append, List.take_append_drop, List.take_append_drop]
  omega

theorem batch_yields {start : Std.Usize} (less : start.val < log.events.val.length) (fits : bytes log.events.val ≤ Usize.max) :
    Yields (log_rs.Log.batch clone log start) fun (next, size) => start.val < next.val ∧ next.val ≤ log.events.val.length ∧
      size.val = bytes ((log.events.val.drop start.val).take (next.val - start.val)) := by
  have returns : IsOk (log_rs.Log.batch clone log start) := by
    refine isOk_loop' (fun (i, size) => i.val ≤ log.events.val.length ∧ size.val + bytes (log.events.val.drop i.val) ≤ Usize.max)
      (fun s => log.events.val.length - s.1.val) ⟨by omega, by
        have := bytes_drop_le log.events.val start.val log.events.val.length
        rw [List.take_of_length_le (by simp)] at this; simp; omega⟩ fun (i, size) ⟨most, fits⟩ => ?_
    simp only [log_rs.Log.batch_loop.body]
    split
    · rename_i less'
      have less' : i.val < log.events.val.length := by simpa [UScalar.lt_equiv] using less'
      refine yields_bind (isOk_index less') fun o index => yields_bind (isOk_index less) fun _ _ => ?_
      have index := index_ok index
      rw [List.getElem?_eq_getElem less'] at index
      rw [List.drop_eq_getElem_cons less', Option.some.inj index] at fits
      simp only [bytes, List.map_cons, List.sum_cons] at fits
      split
      · refine yields_bind (isOk_add_usize (by omega)) fun _ added => yields_bind (isOk_add_usize ?_) fun j more => yields_ok.2 ?_
        · have := length_le log.events; change i.val + 1 ≤ _; omega
        have added := add_ok added; have more : j.val = i.val + 1 := add_ok more
        dsimp only [Next]
        refine ⟨⟨by omega, ?_⟩, by omega⟩
        simp only [bytes, more]; omega
      · simp [Next]
    · simp [Next]
  obtain ⟨⟨next, size⟩, h⟩ := returns
  have place := batch_ok h (List.getElem?_eq_getElem less)
  have ⟨_, size⟩ := batch_size_ok h
  refine ⟨_, h, ?_, ?_, size⟩
  · rw [place, List.drop_eq_getElem_cons less, List.takeWhile_cons_of_pos (by simp)]; simp
  · have := (List.takeWhile_prefix (p := fun o : log_rs.Ordered V => decide (o.batch.val = log.events.val[start.val].batch.val)) (l := log.events.val.drop start.val)).length_le
    rw [List.length_drop] at this; omega

/-- What a write reads. -/
theorem poll_loop_yields {start : Std.Usize} (most : start.val ≤ log.events.val.length) (fits : bytes log.events.val ≤ Usize.max) :
    Yields (log_rs.Log.poll_loop0 clone log.events log.current log.blobs log.position log.durable log.compacted_to log.pending log.ready_at
      log.write_at log.look_at log.write log.files log.written log.compacted log.compaction log.is_replaced start start 0#usize)
      fun («end», size) => start.val ≤ «end».val ∧ «end».val ≤ log.events.val.length ∧ (start.val < log.events.val.length → start.val < «end».val) ∧
        size.val ≤ bytes log.events.val := by
  refine yields_loop (fun (i, size) => start.val ≤ i.val ∧ i.val ≤ log.events.val.length ∧ size.val = bytes ((log.events.val.drop start.val).take (i.val - start.val)))
    _ (fun s => log.events.val.length - s.1.val) ⟨Nat.le_refl _, most, by simp [bytes]⟩ fun (i, size) ⟨order, most, same⟩ => ?_
  have less := bytes_drop_le log.events.val start.val (i.val - start.val)
  simp only [log_rs.Log.poll_loop0.body]
  split
  · rename_i more
    have more : i.val < log.events.val.length := by simpa [UScalar.lt_equiv] using more
    refine yields_seq (batch_yields (log := log) more fits) fun (next, size') ⟨later, most', same'⟩ => ?_
    have total := bytes_drop (events := log.events.val) order (Nat.le_of_lt later)
    have less' := bytes_drop_le log.events.val start.val (next.val - start.val)
    simp only [uncurry_apply_pair]
    split
    · rename_i after
      have after : start.val < i.val := by simpa [UScalar.lt_equiv] using after
      refine yields_bind (isOk_add_usize (by omega)) fun _ added => yields_bind write_yields.isOk fun _ _ => ?_
      have added := add_ok added
      split
      · exact yields_ok.2 ⟨order, most, fun _ => after, by dsimp only; omega⟩
      · exact yields_ok.2 (by dsimp only; exact ⟨⟨by omega, most', by omega⟩, by omega⟩)
    · refine yields_bind (isOk_add_usize (by omega)) fun _ added => yields_ok.2 ?_
      have added := add_ok added
      dsimp only
      exact ⟨⟨by omega, most', by omega⟩, by omega⟩
  · rename_i more
    have more : ¬ i.val < log.events.val.length := by simpa [UScalar.lt_equiv] using more
    exact yields_ok.2 (by dsimp only; exact ⟨order, most, fun _ => by omega, by omega⟩)

theorem isOk_take_positions {count : Std.Usize} {p : key_rs.Position} (fits : p.val + count.val < 2 ^ 64) :
    IsOk (log_rs.Log.poll_loop1 { start := 0#usize, «end» := count } p) := by
  refine isOk_loop' (fun (iter, p') => iter.«end» = count ∧ iter.start.val ≤ count.val ∧ p'.val = p.val + iter.start.val)
    (fun s => count.val - s.1.start.val) ⟨rfl, by simp, by simp⟩ fun (iter, p') ⟨«end», bound, place⟩ => ?_
  have next := core.iter.range.IteratorRange.next_UScalar_spec (cloneInst := core.clone.CloneUsize) (partialOrdInst := core.cmp.PartialOrdUsize)
    (fun _ => rfl) (fun _ _ => by simp [core.cmp.impls.PartialOrdUsize.lt]) iter
  obtain ⟨⟨o, iter'⟩, called⟩ := isOk_spec next
  rw [called] at next
  simp only [WP.spec_ok, WP.uncurry'_pair] at next
  obtain ⟨next, end'⟩ := next
  rw [«end»] at next end'
  simp only [log_rs.Log.poll_loop1.body]
  refine yields_bind ⟨_, called⟩ fun x same => ?_
  cases Result.ok_injective (called.symm.trans same)
  simp only [uncurry_apply_pair]
  split at next <;> obtain ⟨rfl, next⟩ := next
  · refine yields_bind (isOk_next_position (by omega)) fun p₁ more => yields_ok.2 ?_
    have := next_position_ok more
    dsimp only [Next]
    exact ⟨⟨end', by omega, by omega⟩, by omega⟩
  · simp [Next]

theorem isOk_to_vec (clones : ClonesOk clone) (s : Slice (log_rs.Ordered V)) : IsOk (alloc.slice.Slice.to_vec (log_rs.Ordered.Insts.CoreCloneClone clone) s) := by
  obtain ⟨v, h⟩ := isOk_vec_clone (isOk_ordered_clone clones) { slice := s }
  simp only [alloc.vec.CloneVec.clone, bind_tc_eq, bind_ok_iff, ok.injEq] at h
  obtain ⟨s', h, _⟩ := h
  exact isOk_bind ⟨s', h⟩ fun _ _ => ⟨_, rfl⟩

/-! ## `poll` -/

theorem saturating_sub_val (a b : Std.U64) : (core.num.U64.saturating_sub a b).val = a.val - b.val := by
  change (BitVec.ofNat 64 (Max.max 0 (a.val - b.val))).toNat = _
  rw [BitVec.toNat_ofNat, Nat.zero_max, Nat.mod_eq_of_lt]
  have : a.val < 2 ^ 64 := a.bv.isLt
  omega

/-- The positions that a compaction reserves are fewer than its files can need. -/
theorem isOk_reserve {p : key_rs.Position} {written compacted size : Std.Usize} (fits : p.val ≤ 2 ^ 63)
    (sizes : written.val + compacted.val + size.val + 2 ^ 27 ≤ Usize.max) {T : Type} {f : key_rs.Position → key_rs.Position → Result T}
    (rest : ∀ start last, IsOk (f start last)) :
    IsOk (do
      let i8 ← written + compacted
      let i9 ← i8 + size
      let i10 ← log_rs.PART
      let i11 ← i9 / i10
      let count ← i11 + 1#usize
      let start ← key_rs.Position.next p
      let last ← log_rs.Log.poll_loop1 { start := 0#usize, «end» := count } p
      f start last) := by
  have most : Usize.max ≤ 2 ^ 64 - 1 := by have := Usize.bounds_eq; rw [u64_max, U32.max, U32.numBits, UScalarTy.numBits] at this; omega
  refine isOk_bind (isOk_add_usize (by omega)) fun a first => isOk_bind (isOk_add_usize (by have := add_ok first; omega)) fun b second =>
    isOk_bind part_yields.isOk fun part h => ?_
  have first := add_ok first; have second := add_ok second; have part' : part.val = 2 ^ 26 := part_yields.of h
  obtain ⟨c, h, divided⟩ := UScalar.div_spec b (y := part) (by omega)
  rw [part'] at divided
  refine isOk_bind ⟨c, h⟩ fun c' same => ?_
  cases Result.ok_injective (h.symm.trans same)
  have one : (1#usize : Std.Usize).val = 1 := rfl
  refine isOk_bind (isOk_add_usize (by omega)) fun count more => isOk_bind (isOk_next_position (by omega)) fun _ _ => ?_
  have more := add_ok more
  exact isOk_bind (isOk_take_positions (by omega)) fun _ _ => rest _ _

theorem isOk_before {T : Type} {v : alloc.vec.Vec T} {i : Std.Usize} (positive : 0 < i.val) (most : i.val ≤ v.val.length) {U : Type} {f : T → Result U}
    (rest : ∀ a, IsOk (f a)) : IsOk (do
      let j ← i - 1#usize
      let a ← alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice T) v j
      f a) := by
  refine isOk_bind (isOk_sub (show (1#usize : Std.Usize).val ≤ _ from positive)) fun j before => ?_
  have before : j.val = i.val - 1 := (sub_ok before).2
  exact isOk_bind (isOk_index (by omega)) fun _ _ => rest _

theorem isOk_poll (clones : ClonesOk clone) (sorted : IsSorted log.events.val) (now : Std.U64) (fits : Fits log []) (durable : log.durable.val ≤ log.position.val)
    (soon : now.val < 2 ^ 63) : IsOk (log_rs.Log.poll clone log now) := by
  have ⟨positions, _, sizes⟩ := fits
  simp only [List.length_nil, Nat.add_zero, batchBytes, List.map_nil, List.sum_nil] at positions sizes
  simp only [log_rs.Log.poll]
  split
  · simp
  refine isOk_bind burst_yields.isOk fun burst h => isOk_bind ⟨_, rfl⟩ fun paced earlier => isOk_bind ⟨_, rfl⟩ fun start later => ?_
  have value' : burst.val = 60000 := burst_yields.of h
  cases Result.ok_injective earlier; cases Result.ok_injective later
  split
  · simp
  rename_i reached
  -- A write starts at most `WRITE_BURST` before its time.
  have paced : log.write_at.val ≤ now.val + 60000 := by
    have h : ¬ now.val < Max.max log.ready_at.val (log.write_at.val - burst.val) := by
      rw [← saturating_sub_val, ← core.cmp.impls.OrdU64.max_val]; exact mt (UScalar.lt_equiv _ _).2 reached
    omega
  have interval : ∀ a, lift (core.cmp.impls.OrdU64.max log.write_at now) = ok a → IsOk (a + log_rs.WRITE_INTERVAL) := fun a h => by
    cases Result.ok_injective h
    refine isOk_add_u64 ?_
    rw [core.cmp.impls.OrdU64.max_val, log_rs.WRITE_INTERVAL]; simp; omega
  refine isOk_bind ?_ fun look _ => isOk_bind compaction_yields.isOk fun limit h => isOk_bind (isOk_add_usize ?_) fun _ _ => isOk_bind ?_ fun due _ =>
    isOk_bind (isOk_next_position (by omega)) fun n next => isOk_bind (isOk_position_eq _ _) fun same compared => ?_
  · split
    · refine isOk_bind look_yields.isOk fun look h => isOk_add_u64 ?_
      have : look.val = 60000 := look_yields.of h
      omega
    · simp
  · have : limit.val = 2 ^ 26 := compaction_yields.of h
    omega
  · split
    · split
      · simp
      · split
        · exact isOk_has_expired (log := { log with look_at := look }) sorted _
        · simp
    · simp
  have next := next_position_ok next
  -- What follows the choice of the events is the same for each case.
  have written : ∀ (p : key_rs.Position) (write_at look_at : Std.U64) (log' : log_rs.Log V), log'.events = log.events → p.val ≤ 2 ^ 63 →
      ∀ start, log_rs.Log.following_index log' log.durable = ok start → start.val ≤ log.events.val.length := fun p _ _ log' same _ start index => by
    rw [following_index_le index (same ▸ sorted), same]; exact List.length_filter_le _ _
  have chosen : ∀ (p : key_rs.Position) (write_at : Std.U64) {start : Std.Usize}, start.val ≤ log.events.val.length →
      Yields (log_rs.Log.poll_loop0 clone log.events log.current log.blobs p log.durable log.compacted_to log.pending log.ready_at write_at look log.write
        log.files log.written log.compacted log.compaction log.is_replaced start start 0#usize) fun («end», size) => start.val ≤ «end».val ∧
          «end».val ≤ log.events.val.length ∧ (start.val < log.events.val.length → start.val < «end».val) ∧ size.val ≤ bytes log.events.val := fun p write_at _ most =>
    poll_loop_yields (log := { log with position := p, write_at, look_at := look }) most (by dsimp only; omega)
  have finish : ∀ (p : key_rs.Position), p.val ≤ 2 ^ 63 → ∀ {start «end» size : Std.Usize}, start.val ≤ «end».val → «end».val ≤ log.events.val.length →
      (start.val < log.events.val.length → start.val < «end».val) → size.val ≤ bytes log.events.val →
      (∀ {U : Type} {f : log_rs.Ordered V → Result U}, (∀ a, IsOk (f a)) → «end» < alloc.vec.Vec.len log.events → IsOk (do
        let j ← «end» - 1#usize
        let a ← alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice (log_rs.Ordered V)) log.events j
        f a)) ∧ log.written.val + log.compacted.val + size.val + 2 ^ 27 ≤ Usize.max := fun p _ start «end» size order most progress less =>
    ⟨fun rest before => isOk_before (by
      have : «end».val < log.events.val.length := by simpa [UScalar.lt_equiv] using before
      omega) most rest, by omega⟩
  split
  · rename_i empty
    split
    · refine isOk_bind (by simp) fun p chosen' => isOk_bind ⟨_, rfl⟩ fun a h => isOk_bind (interval a h) fun write_at _ =>
        isOk_bind (isOk_following_index _ _) fun start index => ?_
      have small : p.val ≤ 2 ^ 63 := by
        cases Result.ok_injective chosen'; omega
      have most := written p write_at look _ (by rfl) small start index
      obtain ⟨⟨«end», size⟩, h, order, most, progress, less⟩ := chosen p write_at most
      refine isOk_bind ⟨_, h⟩ fun r same => ?_
      cases Result.ok_injective (h.symm.trans same)
      have ⟨last, sizes⟩ := finish p small order most progress less
      simp only [uncurry_apply_pair]
      refine isOk_bind (isOk_range order most) fun _ _ => isOk_bind (isOk_to_vec clones _) fun events _ => ?_
      repeat' split
      all_goals first
        | exact isOk_ok _
        | exact last (fun _ => isOk_ok _) (by assumption)
        | exact isOk_reserve small sizes fun _ _ => last (fun _ => isOk_ok _) (by assumption)
        | exact isOk_reserve small sizes fun _ _ => isOk_ok _
    · split <;> simp
  · refine isOk_bind (by simp) fun p chosen' => isOk_bind ⟨_, rfl⟩ fun a h => isOk_bind (interval a h) fun write_at _ =>
      isOk_bind (isOk_following_index _ _) fun start index => ?_
    have small : p.val ≤ 2 ^ 63 := by
      cases Result.ok_injective chosen'; omega
    have most := written p write_at look _ (by rfl) small start index
    obtain ⟨⟨«end», size⟩, h, order, most, progress, less⟩ := chosen p write_at most
    refine isOk_bind ⟨_, h⟩ fun r same => ?_
    cases Result.ok_injective (h.symm.trans same)
    have ⟨last, sizes⟩ := finish p small order most progress less
    simp only [uncurry_apply_pair]
    refine isOk_bind (isOk_range order most) fun _ _ => isOk_bind (isOk_to_vec clones _) fun events _ => ?_
    repeat' split
    all_goals first
      | exact isOk_ok _
      | exact last (fun _ => isOk_ok _) (by assumption)
      | exact isOk_reserve small sizes fun _ _ => last (fun _ => isOk_ok _) (by assumption)
      | exact isOk_reserve small sizes fun _ _ => isOk_ok _

/-! ## `compact` -/

theorem isOk_divide (copies : Clones clone) (clones : ClonesOk clone) {iter : core.slice.iter.Iter (log_rs.Ordered V)} {start last₀ «end» first₀ : key_rs.Position}
    (positions : ∀ event ∈ rest iter, event.position.val < 2 ^ 63) (less : start.val ≤ «end».val) (small : «end».val < 2 ^ 63)
    (few : (rest iter).length < Usize.max) (fits : bytes (rest iter) ≤ Usize.max) (last₀_small : last₀.val < 2 ^ 63) :
    Yields (log_rs.Log.compact_loop1 clone iter start «end» (alloc.vec.Vec.new _) last₀ 0#usize (alloc.vec.Vec.new _) first₀)
      fun (_, files, events, _) => files.val.length < Usize.max ∧ (files.val.map (bytes ·.2.events.val)).sum + bytes events.val ≤ bytes (rest iter) := by
  refine yields_loop (fun (iter', name', files, last, size, events, _) => (∀ event ∈ rest iter', event.position.val < 2 ^ 63) ∧ name'.val ≤ «end».val ∧
      last.val < 2 ^ 63 ∧ files.val.length + (rest iter').length < Usize.max ∧ events.val.length + (rest iter').length < Usize.max ∧ size.val = bytes events.val ∧
      (files.val.map (bytes ·.2.events.val)).sum + bytes events.val + bytes (rest iter') ≤ bytes (rest iter))
    _ (fun s => (rest s.1).length) ⟨positions, less, last₀_small, by simpa using few, by simpa using few, by simp [bytes], by simp [bytes]⟩ ?_
  rintro ⟨iter', name', files, last, size, events, first⟩ ⟨positions, inside, small', few, few', same, total⟩
  cases remaining : rest iter' with
  | nil =>
    obtain ⟨next, called⟩ := next_nil remaining
    simp only [remaining, List.length_nil, Nat.add_zero, bytes, List.map_nil, List.sum_nil] at few total
    simp only [log_rs.Log.compact_loop1.body, called, bind_ok, uncurry_apply_pair]
    exact yields_ok.2 ⟨few, total⟩
  | cons event l =>
    obtain ⟨next, called, tail⟩ := next_cons remaining
    rw [remaining] at positions few few' total
    have here := positions event (by simp)
    have positions : ∀ event ∈ l, event.position.val < 2 ^ 63 := fun e member => positions e (by simp [member])
    simp only [List.length_cons] at few few'
    have split : bytes (event :: l) = event.event.size.val + bytes l := by simp [bytes]
    rw [split] at total
    simp only [log_rs.Log.compact_loop1.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_position_le _ _) fun _ _ => ?_
    split
    · refine yields_bind part_yields.isOk fun part _ => ?_
      have full : Yields (if size ≥ part then do
            let b1 ← core.cmp.PartialOrd.lt.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition name' «end»
            let (p, v, i1, v1, p1) ← if b1 then do
                let files2 ← alloc.vec.Vec.push files (name', ({ first, last, events } : log_rs.File V))
                let name2 ← key_rs.Position.next name'
                let first2 ← key_rs.Position.next last
                ok (name2, files2, 0#usize, alloc.vec.Vec.new (log_rs.Ordered V), first2)
              else ok (name', files, size, events, first)
            ok (p, v, i1, v1, p1, next)
          else ok (name', files, size, events, first, next)) fun (name₁, files₁, size₁, events₁, _, iter₁) => iter₁ = next ∧ name₁.val ≤ «end».val ∧
            files₁.val.length + l.length < Usize.max ∧ events₁.val.length + l.length + 1 < Usize.max ∧ size₁.val = bytes events₁.val ∧
            (files₁.val.map (bytes ·.2.events.val)).sum + bytes events₁.val + (event.event.size.val + bytes l) ≤ bytes (rest iter) := by
        split
        · refine yields_bind (isOk_position_lt _ _) fun free compared => ?_
          have compared := position_compares.1 compared
          split
          · rename_i yes
            rw [compared] at yes
            have yes : name'.val < «end».val := by simpa using yes
            refine yields_seq (P := fun (name₁, files₁, size₁, events₁, _) => name₁.val ≤ «end».val ∧
              files₁.val.length + l.length < Usize.max ∧ events₁.val.length + l.length + 1 < Usize.max ∧ size₁.val = bytes events₁.val ∧
              (files₁.val.map (bytes ·.2.events.val)).sum + bytes events₁.val + (event.event.size.val + bytes l) ≤ bytes (rest iter)) ?_ fun (_, _, _, _, _) h => yields_ok.2 ⟨rfl, h⟩
            refine yields_bind (isOk_push _ (by omega)) fun files₂ pushed => yields_bind (isOk_next_position (by omega)) fun name₂ next₂ =>
              yields_bind (isOk_next_position (by omega)) fun _ _ => yields_ok.2 ?_
            have pushed := push_ok pushed; have next₂ := next_position_ok next₂
            have sum : (files₂.val.map (bytes ·.2.events.val)).sum = (files.val.map (bytes ·.2.events.val)).sum + bytes events.val := by rw [pushed]; simp
            refine ⟨by omega, by rw [pushed]; simp; omega, by simp [alloc.vec.Vec.new]; omega, by simp [alloc.vec.Vec.new, bytes], ?_⟩
            have empty : bytes (alloc.vec.Vec.new (log_rs.Ordered V)).val = 0 := by simp [bytes, alloc.vec.Vec.new]
            rw [sum, empty]; exact total
          · simp only [bind_ok, uncurry_apply_pair]
            exact yields_ok.2 (by dsimp only; exact ⟨rfl, inside, by omega, by omega, same, total⟩)
        · exact yields_ok.2 (by dsimp only; exact ⟨rfl, inside, by omega, by omega, same, total⟩)
      refine yields_seq full fun (name₁, files₁, size₁, events₁, first₁, iter₁) ⟨equal, inside₁, few₁, few₁', same₁, total₁⟩ => ?_
      subst equal
      refine yields_bind (isOk_add_usize (by omega)) fun size₂ added => yields_bind (isOk_ordered_clone clones _) fun event' cloned => ?_
      cases ordered_clones copies _ _ cloned
      refine yields_bind (isOk_push _ (by omega)) fun events₂ pushed => yields_ok.2 ?_
      have pushed := push_ok pushed; have added := add_ok added
      have sum : bytes events₂.val = bytes events₁.val + event.event.size.val := by rw [pushed, bytes_append]; simp [bytes]
      refine ⟨⟨?_, inside₁, here, ?_, ?_, ?_, ?_⟩, ?_⟩ <;> simp only [tail]
      · exact positions
      · omega
      · rw [pushed]; simp only [List.length_append, List.length_singleton]; omega
      · omega
      · rw [sum]; omega
      · simp
    · refine yields_ok.2 ⟨⟨?_, inside, small', ?_, ?_, same, ?_⟩, ?_⟩ <;> simp only [tail]
      · exact positions
      · omega
      · omega
      · omega
      · simp

theorem isOk_file_sizes {iter : core.slice.iter.Iter (key_rs.Position × log_rs.File V)} (bs) (fits : ((rest iter).map (bytes ·.2.events.val)).sum ≤ Usize.max) :
    IsOk (log_rs.Log.compact_loop2 iter bs 0#usize) := by
  refine isOk_loop' (fun (iter, _, size) => size.val + ((rest iter).map (bytes ·.2.events.val)).sum ≤ Usize.max) (fun s => (rest s.1).length) (by simpa using fits)
    fun (iter, set, size) fits => ?_
  cases remaining : rest iter with
  | nil => obtain ⟨iter', called⟩ := next_nil remaining; simp [log_rs.Log.compact_loop2.body, called, Next]
  | cons a l =>
    obtain ⟨iter', called, tail⟩ := next_cons remaining
    simp only [remaining, List.map_cons, List.sum_cons] at fits
    simp only [log_rs.Log.compact_loop2.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_set_insert cmpOk_position _ _) fun _ _ => yields_bind (isOk_file_size _ (by omega)) fun _ sized =>
      yields_bind (isOk_add_usize (by have := file_size_ok sized; omega)) fun _ added => yields_ok.2 ?_
    have sized := file_size_ok sized; have added := add_ok added
    exact ⟨by simp only [tail]; omega, by simp [tail]⟩

/-- What is kept, is not larger than what there was. -/
theorem bytes_filter_le (events : List (log_rs.Ordered V)) (p : log_rs.Ordered V → Bool) : bytes (events.filter p) ≤ bytes events := by
  induction events with
  | nil => simp
  | cons a l ih =>
    simp only [bytes, List.filter_cons] at ih ⊢
    split <;> simp only [List.map_cons, List.sum_cons] <;> omega

theorem isOk_compact (copies : Clones clone) (clones : ClonesOk clone) (sorted : IsSorted log.events.val) (fits : Fits log [])
    (positions : ∀ event ∈ log.events.val, event.position.val ≤ log.position.val) (durable : log.durable.val ≤ log.position.val)
    (reserved : ∀ start last time, log.compaction = some (start, last, time) → start.val ≤ last.val) : IsOk (log_rs.Log.compact clone log) := by
  have ⟨position, few, sizes⟩ := fits
  simp only [List.length_nil, Nat.add_zero] at position few
  simp only [log_rs.Log.compact]
  cases reservation : log.compaction with
  | none => exact isOk_bind ⟨_, rfl⟩ fun flow branch => by cases Result.ok_injective branch; exact isOk_bind ⟨_, rfl⟩ fun _ _ => ⟨_, rfl⟩
  | some r =>
    obtain ⟨start, «end», time⟩ := r
    refine isOk_bind ⟨_, rfl⟩ fun flow branch => ?_
    cases Result.ok_injective branch
    simp only [uncurry_apply_pair]
    refine isOk_bind ?_ fun b isDurable => ?_
    · simp only [log_rs.Log.is_durable]
      split
      · simp
      · exact isOk_position_le _ _
    split
    · rename_i yes; subst yes
      have ⟨_, isDurable⟩ := is_durable_ok isDurable
      refine isOk_bind (isOk_expired (log := { log with compacted_to := «end», compaction := some (start, «end», time) }) sorted _ _) fun expired _ => ?_
      simp only [core.mem.take, alloc.vec.Vec.Insts.CoreDefaultDefault.default, alloc.vec.IntoIteratorVec.into_iter, bind_ok, uncurry_apply_pair]
      have returns : IsOk (log_rs.Log.compact_loop0 log.events (alloc.vec.Vec.new (log_rs.Ordered V)) expired) := by
        refine isOk_loop' (fun (iter, v) => v.val.length + (alloc.vec.Vec.val iter).length < Usize.max) (fun s => (alloc.vec.Vec.val s.1).length)
          (by simpa [alloc.vec.Vec.new] using few) fun (iter, v) less => ?_
        cases remaining : alloc.vec.Vec.val iter with
        | nil => obtain ⟨iter', called⟩ := next_owned_nil remaining; simp [log_rs.Log.compact_loop0.body, called, Next]
        | cons a l =>
          obtain ⟨iter', called, tail⟩ := next_owned_cons remaining
          simp only [remaining, List.length_cons] at less
          simp only [log_rs.Log.compact_loop0.body, called, bind_ok, uncurry_apply_pair]
          refine yields_bind (isOk_set_contains cmpOk_position (fun _ => ⟨_, rfl⟩) _ _) fun _ _ => ?_
          split
          · exact yields_ok.2 ⟨by simp only [tail]; omega, by simp [tail]⟩
          · refine yields_bind (isOk_push _ (by omega)) fun _ pushed => yields_ok.2 ⟨?_, by simp [tail]⟩
            simp only [tail, push_ok pushed, List.length_append, List.length_singleton]; omega
      refine isOk_bind ⟨_, rfl⟩ fun whole same => ?_
      cases Result.ok_injective same
      refine isOk_bind returns fun kept retained => ?_
      have retained : kept.val = log.events.val.filter (·.position ∉ expired.elements) := by rw [retain_ok retained]; simp [alloc.vec.Vec.new]
      have fewer : kept.val.length ≤ log.events.val.length := by rw [retained]; exact List.length_filter_le _ _
      have smaller : bytes kept.val ≤ bytes log.events.val := by rw [retained]; exact bytes_filter_le _ _
      refine isOk_bind ⟨_, rfl⟩ fun last zero => isOk_bind (isOk_next_position ?_) fun first _ => isOk_bind ⟨_, rfl⟩ fun iter started => ?_
      · cases Result.ok_injective zero; decide
      have zero : last.val = 0 := by cases Result.ok_injective zero; rfl
      have started := iter_vec_ok started
      obtain ⟨⟨name', files, events, first'⟩, h, few', total⟩ := isOk_divide copies clones (iter := iter) (start := start) (last₀ := last) («end» := «end») (first₀ := first)
        (fun event member => by
          rw [started, retained] at member
          have := positions event (List.mem_filter.1 member).1; omega) (reserved _ _ _ reservation) (by omega) (by rw [started]; omega) (by rw [started]; omega) (by omega)
      refine isOk_bind ⟨_, h⟩ fun r same => ?_
      cases Result.ok_injective (h.symm.trans same)
      simp only [uncurry_apply_pair]
      refine isOk_bind (isOk_push _ few') fun files' pushed => isOk_bind ⟨_, rfl⟩ fun iter' started' => isOk_bind (isOk_file_sizes _ ?_) fun _ _ => ⟨_, rfl⟩
      rw [iter_vec_ok started', push_ok pushed]
      rw [started] at total
      simp only [List.map_append, List.map_cons, List.map_nil, List.sum_append, List.sum_cons, List.sum_nil, Nat.add_zero]; omega
    · simp

/-! ## Opening -/

/-- The numbers of the files are smaller than the largest ones, like those of a log. The size that `open` counts for a file is at most
that of its events and `REQUEST`. -/
structure FilesFit (files : List (key_rs.Position × log_rs.File V)) : Prop where
  positions : ∀ file ∈ files, file.1.val < 2 ^ 63 ∧ file.2.last.val < 2 ^ 63
  events : (files.map (·.2.events.val.length)).sum < Usize.max
  bytes : (files.map (bytes ·.2.events.val + 2 ^ 16)).sum ≤ Usize.max

variable {map : alloc.collections.btree.map.BTreeMap key_rs.Position (log_rs.File V) alloc.alloc.Global}

theorem position_max_yields (a b : key_rs.Position) : Yields (core.cmp.Ord.max.trait_default key_rs.Position.Insts.CoreCmpOrd a b) fun c => c = a ∨ c = b := by
  exact (isOk_position_max a b).imp fun _ h => ⟨h, (position_max_ok h).2.2⟩

theorem isOk_next_name (fits : FilesFit map.entries) : IsOk (log_rs.next map) := by
  simp only [log_rs.next]
  refine isOk_bind ⟨0#u64, rfl⟩ fun last zero => isOk_bind ⟨_, rfl⟩ fun iter started => ?_
  cases Result.ok_injective zero; cases Result.ok_injective started
  obtain ⟨last, h, small⟩ : Yields (log_rs.next_loop ⟨map.entries⟩ 0#u64) fun last => last.val < 2 ^ 63 := by
    refine yields_loop (fun (iter, last) => (∀ file ∈ iter.entries, file.2.last.val < 2 ^ 63) ∧ last.val < 2 ^ 63) _ (fun s => s.1.entries.length)
      ⟨fun file member => (fits.positions file member).2, by decide⟩ fun (iter, last) ⟨all, small⟩ => ?_
    simp only [log_rs.next_loop.body, alloc.collections.btree.map.Values.Insts.CoreIterTraitsIteratorIteratorSharedAV.next, bind_ok, uncurry_apply_pair]
    cases remaining : iter.entries with
    | nil => exact yields_ok.2 small
    | cons file l =>
      rw [remaining] at all
      simp only [List.head?_cons, Option.map_some, List.tail_cons]
      refine yields_seq (position_max_yields _ _) fun last' one => yields_ok.2 ⟨⟨fun f member => all f (by simp [member]), ?_⟩, by simp⟩
      rcases one with rfl | rfl
      · exact small
      · exact all file (by simp)
  exact isOk_bind ⟨_, h⟩ fun _ same => by cases Result.ok_injective (h.symm.trans same); exact isOk_next_position (by omega)

theorem isOk_compaction_end (ascending : map.entries.Pairwise (·.1.val < ·.1.val)) (fits : FilesFit map.entries) (n : key_rs.Position) :
    IsOk (log_rs.compaction_end map n) := by
  simp only [log_rs.compaction_end]
  refine isOk_bind ⟨0#u64, rfl⟩ fun last zero => isOk_bind (isOk_next_position (by cases Result.ok_injective zero; decide)) fun first _ => ?_
  refine isOk_loop' (fun _ => True) (fun s => 2 ^ 63 - s.1.val) trivial fun (n, first) _ => ?_
  simp only [log_rs.compaction_end_loop.body]
  refine yields_bind (isOk_map_get cmpOk_position (fun _ => ⟨_, rfl⟩) _ _) fun o found => ?_
  cases o with
  | none => simp [Next]
  | some file =>
    have ⟨here, last⟩ := fits.positions _ ((map_get_ok position_orders found ascending file).1 rfl)
    dsimp only at here last ⊢
    refine yields_bind (isOk_bind ⟨_, rfl⟩ fun _ _ => ⟨_, rfl⟩) fun _ _ => ?_
    split
    · simp [Next]
    refine yields_bind ?_ fun _ _ => ?_
    · simp [core.cmp.PartialOrd.ge.trait_default, core.cmp.PartialOrd.ge.default, core.cmp.PartialOrd.ge_body,
        key_rs.Position.Insts.CoreCmpPartialOrdPosition.partial_cmp, key_rs.Position.Insts.CoreCmpOrd.cmp]
    split
    · simp [Next]
    refine yields_bind (isOk_next_position (by omega)) fun _ _ => yields_bind (isOk_next_position (by omega)) fun n' next => yields_ok.2 ⟨trivial, ?_⟩
    have := next_position_ok next
    dsimp only; omega

theorem isOk_last_compaction (ascending : map.entries.Pairwise (·.1.val < ·.1.val)) (fits : FilesFit map.entries) : IsOk (log_rs.last_compaction map) := by
  simp only [log_rs.last_compaction]
  refine isOk_bind ⟨0#u64, rfl⟩ fun last zero => isOk_bind (isOk_next_position (by cases Result.ok_injective zero; decide)) fun first _ => isOk_bind ⟨_, rfl⟩ fun iter _ => ?_
  refine isOk_loop' (fun _ => True) (fun s => s.1.entries.length) trivial fun (iter, p, p') _ => ?_
  simp only [log_rs.last_compaction_loop.body, alloc.collections.btree.map.Iter.Insts.CoreIterTraitsIteratorIteratorPairSharedAKSharedAV.next, bind_ok,
    uncurry_apply_pair]
  cases remaining : iter.entries with
  | nil => simp [Next]
  | cons entry l =>
    simp only [List.head?_cons, List.tail_cons]
    refine yields_bind (isOk_position_lt _ _) fun _ _ => ?_
    split
    · refine yields_bind (isOk_compaction_end ascending fits _) fun o _ => ?_
      cases o <;> simp [Next]
    · simp [Next]

theorem isOk_position_gt (a b : key_rs.Position) : IsOk (core.cmp.PartialOrd.gt.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition a b) := by
  simp [core.cmp.PartialOrd.gt.trait_default, core.cmp.PartialOrd.gt.default, core.cmp.PartialOrd.gt_body,
    key_rs.Position.Insts.CoreCmpPartialOrdPosition.partial_cmp, key_rs.Position.Insts.CoreCmpOrd.cmp]

theorem push_events_yields {iter : alloc.vec.into_iter.IntoIter (log_rs.Ordered V)} (less : log.events.val.length + (alloc.vec.Vec.val iter).length < Usize.max) :
    Yields (log_rs.Log.open_loop0_loop0 iter log) fun log' => log'.position = log.position ∧ log'.written = log.written ∧ log'.compacted = log.compacted ∧
      log'.events.val.length = log.events.val.length + (alloc.vec.Vec.val iter).length := by
  have returns : IsOk (log_rs.Log.open_loop0_loop0 iter log) := by
    refine isOk_loop' (fun (iter, log) => log.events.val.length + (alloc.vec.Vec.val iter).length < Usize.max) (fun s => (alloc.vec.Vec.val s.1).length) less
      fun (iter, log) less => ?_
    cases remaining : alloc.vec.Vec.val iter with
    | nil => obtain ⟨iter', called⟩ := next_owned_nil remaining; simp [log_rs.Log.open_loop0_loop0.body, called, Next]
    | cons a l =>
      obtain ⟨iter', called, tail⟩ := next_owned_cons remaining
      simp only [remaining, List.length_cons] at less
      simp only [log_rs.Log.open_loop0_loop0.body, called, bind_ok, uncurry_apply_pair]
      refine yields_bind (isOk_log_push _ (by omega)) fun log' pushed => yields_ok.2 ⟨?_, by simp [tail]⟩
      obtain ⟨events', current', rfl, same, _⟩ := push_event_ok (value := fun _ : V => .start) pushed
      simp only [tail, same, List.length_append, List.length_singleton]; omega
  obtain ⟨log', h⟩ := returns
  obtain ⟨events, current, rfl, same, _⟩ := push_events_ok (value := fun _ : V => .start) h
  exact ⟨_, h, rfl, rfl, rfl, by simp [same]⟩

theorem isOk_open (ascending : map.entries.Pairwise (·.1.val < ·.1.val)) (fits : FilesFit map.entries) (blobs) : IsOk (log_rs.Log.open map blobs) := by
  simp only [log_rs.Log.open]
  refine isOk_bind (isOk_last_compaction ascending fits) fun (start, «end») _ => isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ⟨0#u64, rfl⟩ fun p zero =>
    isOk_bind ⟨_, rfl⟩ fun _ _ => isOk_bind ⟨⟨map.entries⟩, rfl⟩ fun iter started => ?_
  cases Result.ok_injective zero; cases Result.ok_injective started
  have zero : (0#usize : Std.Usize).val = 0 := rfl
  refine isOk_loop' (fun (iter, log) => (∀ file ∈ iter.entries, file.2.last.val < 2 ^ 63) ∧ log.position.val < 2 ^ 63 ∧
      log.events.val.length + (iter.entries.map (·.2.events.val.length)).sum < Usize.max ∧
      log.written.val + log.compacted.val + (iter.entries.map (bytes ·.2.events.val + 2 ^ 16)).sum ≤ Usize.max) (fun s => s.1.entries.length)
    ⟨fun file member => (fits.positions file member).2, show (0 : Nat) < _ by decide, by simpa [alloc.vec.Vec.new] using fits.events, by simpa using fits.bytes⟩
    fun (iter, log) ⟨last, small, few, sizes⟩ => ?_
  simp only [log_rs.Log.open_loop0.body, alloc.collections.btree.map.IntoIter.Insts.CoreIterTraitsIteratorIteratorPair.next, bind_ok, uncurry_apply_pair]
  cases remaining : iter.entries with
  | nil => simp [Next]
  | cons entry l =>
    obtain ⟨n, file⟩ := entry
    simp only [remaining, List.map_cons, List.sum_cons] at last few sizes
    have here : file.last.val < 2 ^ 63 := last (n, file) (by simp)
    have others : ∀ file ∈ l, file.2.last.val < 2 ^ 63 := fun f member => last f (by simp [member])
    simp only [List.head?_cons, List.tail_cons]
    refine yields_bind (isOk_position_le _ _) fun _ _ => yields_bind (by split; exact isOk_position_le _ _; simp) fun isInside _ => ?_
    refine yields_seq (P := fun (log₁, file₁) => file₁ = file ∧ log₁.position = log.position ∧ log₁.events = log.events ∧ log₁.written = log.written ∧
        log₁.compacted.val = log.compacted.val + if isInside then bytes file.events.val else 0) ?_ fun (log₁, file₁) ⟨same, position, events, written, compacted⟩ => ?_
    · split
      · refine yields_bind (isOk_file_size _ (by omega)) fun size sized => yields_bind (isOk_add_usize (by have := file_size_ok sized; omega)) fun _ added => yields_ok.2 ?_
        exact ⟨rfl, rfl, rfl, rfl, by rw [add_ok added, file_size_ok sized]⟩
      · exact yields_ok.2 ⟨rfl, rfl, rfl, rfl, rfl⟩
    subst same
    refine yields_bind (isOk_is_opening _) fun opening _ => ?_
    refine yields_seq (P := fun log₂ => log₂.position = log.position ∧ log₂.events = log.events ∧
        log₂.written.val + log₂.compacted.val ≤ log.written.val + log.compacted.val + (bytes file₁.events.val + 2 ^ 16)) ?_ fun log₂ ⟨position, events, more⟩ => ?_
    · split
      · refine yields_ok.2 ⟨position, events, ?_⟩
        rw [written, compacted]; split <;> omega
      · refine yields_bind (isOk_set_insert cmpOk_position _ _) fun (_, _) _ => ?_
        simp only [uncurry_apply_pair]
        cases isInside with
        | true =>
          simp only [ite_true] at compacted
          simp only [ite_true, bind_ok]
          exact yields_ok.2 ⟨position, events, by dsimp only; rw [written, compacted]; omega⟩
        | false =>
          simp only [Bool.false_eq_true, ite_false] at compacted
          simp only [Bool.false_eq_true, ite_false]
          refine yields_seq (P := fun total => total.val = log.written.val + (bytes file₁.events.val + 2 ^ 16)) ?_ fun total equal =>
            yields_ok.2 ⟨position, events, by dsimp only; rw [equal, compacted]; omega⟩
          refine yields_bind (isOk_file_size _ (by omega)) fun size sized => yields_bind request_yields.isOk fun request h => ?_
          have sized := file_size_ok sized; have h : request.val = 2 ^ 16 := request_yields.of h
          refine yields_bind (isOk_add_usize (by omega)) fun a first => ?_
          have first := add_ok first
          obtain ⟨b, second⟩ := isOk_add_usize (a := log₁.written) (b := a) (by rw [written]; omega)
          exact ⟨b, second, (add_ok second).trans (by rw [written, first, sized, h])⟩
    have ⟨skip₂, skip₃, skip₄⟩ : log₂.position.val < 2 ^ 63 ∧ log₂.events.val.length + (l.map (·.2.events.val.length)).sum < Usize.max ∧
        log₂.written.val + log₂.compacted.val + (l.map (bytes ·.2.events.val + 2 ^ 16)).sum ≤ Usize.max :=
      ⟨by rw [position]; exact small, by rw [events]; omega, by omega⟩
    have use : ∀ log₃ : log_rs.Log V, log₃.position = file₁.last ∧ log₃.written = log₂.written ∧ log₃.compacted = log₂.compacted ∧
        log₃.events.val.length = log₂.events.val.length + file₁.events.val.length →
        log₃.position.val < 2 ^ 63 ∧ log₃.events.val.length + (l.map (·.2.events.val.length)).sum < Usize.max ∧
        log₃.written.val + log₃.compacted.val + (l.map (bytes ·.2.events.val + 2 ^ 16)).sum ≤ Usize.max := fun log₃ ⟨h₁, h₂, h₃, h₄⟩ => by
      rw [h₁, h₂, h₃, h₄, events]; exact ⟨here, by omega, skip₄⟩
    have pushed : Yields (log_rs.Log.open_loop0_loop0 file₁.events { log₂ with position := file₁.last }) fun log₃ => log₃.position = file₁.last ∧
        log₃.written = log₂.written ∧ log₃.compacted = log₂.compacted ∧ log₃.events.val.length = log₂.events.val.length + file₁.events.val.length :=
      push_events_yields (by dsimp only; rw [events]; omega)
    have next : IsOk (key_rs.Position.next log₂.position) := isOk_next_position (by rw [position]; omega)
    split
    · refine yields_bind next fun _ _ => yields_bind (isOk_position_gt _ _) fun _ _ => ?_
      split
      · simp [Next]
      · refine yields_bind ⟨file₁.events, rfl⟩ fun _ same => ?_
        cases Result.ok_injective same
        exact yields_seq pushed fun log₃ facts => yields_ok.2 ⟨⟨others, use log₃ facts⟩, by simp⟩
    · refine yields_bind (isOk_position_gt _ _) fun _ _ => ?_
      split
      · refine yields_bind (isOk_position_eq _ _) fun _ _ => ?_
        split
        · refine yields_bind next fun _ _ => yields_bind (isOk_position_gt _ _) fun _ _ => ?_
          split
          · simp [Next]
          · refine yields_bind ⟨file₁.events, rfl⟩ fun _ same => ?_
            cases Result.ok_injective same
            exact yields_seq pushed fun log₃ facts => yields_ok.2 ⟨⟨others, use log₃ facts⟩, by simp⟩
        · exact yields_ok.2 ⟨⟨others, skip₂, skip₃, skip₄⟩, by simp⟩
      · exact yields_ok.2 ⟨⟨others, skip₂, skip₃, skip₄⟩, by simp⟩

/-! ## Reachable states -/

variable (clone) in
/-- Every call on a log returns if the numbers fit. `now` is in milliseconds since 1970. -/
structure LogReturns (log : log_rs.Log V) : Prop where
  poll : ∀ now : Std.U64, now.val < 2 ^ 63 → Fits log [] → IsOk (log_rs.Log.poll clone log now)
  append : ∀ batch time (now : Std.U64), now.val < 2 ^ 63 → Fits log batch.events.val → IsOk (log_rs.Log.append clone log batch time now)
  created : Fits log [] → IsOk (log_rs.Log.created clone log)
  «exists» : ∀ file, Fits log [] → IsOk (log_rs.Log.exists clone log file)
  compact : Fits log [] → IsOk (log_rs.Log.compact clone log)
  compacted : ∀ now, IsOk (log_rs.Log.impl.compacted clone log now)
  current : ∀ prefixes, IsOk (log_rs.Log.impl.current clone log prefixes)
  following : ∀ prefixes after, IsOk (log_rs.Log.following clone log prefixes after)
  is_durable : ∀ position, IsOk (log_rs.Log.is_durable clone log position)
  has_room : IsOk (log_rs.Log.has_room clone log)
  stored : ∀ blob now, IsOk (log_rs.Log.stored clone log blob now)

theorem logReturns (copies : Clones clone) (clones : ClonesOk clone) (sorted : IsSorted log.events.val)
    (index : IsIndex log.current.entries (viewLog value log.events.val)) (durable : log.durable.val ≤ log.position.val)
    (positions : ∀ event ∈ log.events.val, event.position.val ≤ log.position.val) (pending : log.pending.val ≤ bytes log.events.val)
    (written : ∀ last size, log.write = some (last, size) → size.val ≤ log.pending.val)
    (reserved : ∀ start last time, log.compaction = some (start, last, time) → start.val ≤ last.val) : LogReturns clone log := by
  have created : Fits log [] → IsOk (log_rs.Log.created clone log) := fun fits =>
    isOk_created fits durable fun last size write => ⟨written _ _ write, (written _ _ write).trans pending⟩
  constructor
  · exact fun now soon fits => isOk_poll clones sorted now fits durable soon
  · exact fun batch time now soon fits => isOk_append sorted batch time now fits pending soon
  · exact created
  · exact fun file fits => isOk_exists file (created fits)
  · exact fun fits => isOk_compact copies clones sorted fits positions durable reserved
  · exact isOk_compacted
  · exact isOk_current clones sorted index
  · exact isOk_following clones sorted
  · intro position
    simp only [log_rs.Log.is_durable]
    split
    · simp
    · exact isOk_position_le _ _
  · exact isOk_bind pending_yields.isOk fun _ _ => ⟨_, rfl⟩
  · exact fun blob now => isOk_bind (isOk_map_insert cmpOk_blob _ _ _) fun (_, _) _ => ⟨_, rfl⟩

/-- The functions of `log.rs` return in every state that the system reaches. -/
theorem log_returns {code : String → Component} (copies : Clones clone) (clones : ClonesOk clone) {t : State V} (reachable : Reachable value code clone t) :
    (∀ files, t.IsRead files → FilesFit files.entries → IsOk (log_rs.next files) ∧ ∀ blobs, IsOk (log_rs.Log.open files blobs)) ∧
      ∀ id p, t.processes id = some p → LogReturns clone p.log := by
  refine ⟨fun files read fits => ⟨isOk_next_name fits, isOk_open read.1 fits⟩, fun id p held => ?_⟩
  obtain ⟨s, layout, reached, sim⟩ := simulates copies reachable
  obtain ⟨process, held', runs⟩ := sim.process held
  have rep := runs.log
  have bounds := bounds_ok (Protocol.invariant reached) held'
  refine logReturns copies clones (rep.sorted bounds.sorted) (rep.events ▸ rep.current) (by rw [rep.durable, rep.position]; exact bounds.durable)
    (fun event member => ?_) (by rw [rep.unwritten]; exact bytes_filter_le _ _) (fun last size write => ?_) fun start last time reservation => ?_
  · have : view value event ∈ process.events := by rw [← rep.events]; exact List.mem_map_of_mem member
    rw [rep.position]
    rcases List.mem_append.1 this with old | new
    · exact (bounds.log _ old).2.trans bounds.durable
    · exact (bounds.pending _ new).2
  · rw [rep.unwritten, rep.written _ _ write]
    refine Nat.le_trans (Nat.le_of_eq ?_) (bytes_filter_le (p.log.events.val.filter (process.durable < ·.position.val)) (·.position.val ≤ last.val))
    rw [List.filter_filter]; refine congrArg bytes (List.filter_congr fun event _ => ?_); simp [and_comm]
  · have same := rep.reserved
    rw [reservation] at same
    cases other : process.reserved with
    | none => simp [other] at same
    | some r =>
      have := (Protocol.gap reached id process r.1 r.2 held' other).1
      simp [other] at same; omega

end Locket.Code
