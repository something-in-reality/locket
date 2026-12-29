import Locket.Code.Basic
import Locket.Code.System

/-!
# Calls that return

A call returns if it neither panics nor runs forever. In the translation, an operation on numbers whose result does not fit panics.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result ControlFlow locket

/-- A call returns a result. -/
def IsOk {α : Type u} (x : Result α) : Prop := ∃ a, x = ok a

@[simp] theorem isOk_ok {α : Type u} (a : α) : IsOk (ok a) := ⟨a, rfl⟩

theorem isOk_bind {α : Type u} {β : Type v} {x : Result α} {f : α → Result β} (h : IsOk x) (rest : ∀ a, x = ok a → IsOk (f a)) :
    IsOk (Std.bind x f) := by
  obtain ⟨a, h⟩ := h
  obtain ⟨b, h'⟩ := rest a h
  exact ⟨b, bind_ok_iff.2 ⟨a, h, h'⟩⟩

/-- The rule for loops: `P` holds before each round, which returns, and `measure` decreases. -/
theorem isOk_loop {S β : Type} {body : S → Result (ControlFlow S β)} {s : S} (P : S → Prop) (measure : S → Nat) (start : P s)
    (round : ∀ s, P s → IsOk (body s)) (kept : ∀ s s', P s → body s = ok (.cont s') → P s' ∧ measure s' < measure s) : IsOk (loop body s) := by
  generalize equal : measure s = n
  induction n using Nat.strongRecOn generalizing s with
  | ind n ih =>
    obtain ⟨x, step⟩ := round s start
    cases x with
    | cont s' =>
      have := kept s s' start step
      obtain ⟨r, h⟩ := ih _ (equal ▸ this.2) this.1 rfl
      exact ⟨r, loop_ok.2 ⟨_, step, h⟩⟩
    | done r => exact ⟨r, loop_ok.2 ⟨_, step, rfl⟩⟩

/-! ## Operations of the standard library -/

theorem isOk_next {T : Type} (iter : core.slice.iter.Iter T) : IsOk (core.slice.iter.IteratorSliceIter.next iter) := by
  unfold core.slice.iter.IteratorSliceIter.next; split <;> simp

theorem isOk_push {T : Type} {v : alloc.vec.Vec T} (a : T) (less : v.val.length < Usize.max) : IsOk (v.push a) := by
  unfold alloc.vec.Vec.push
  simp only
  split
  · simp
  · rename_i h; exact absurd (by simp; omega) h

theorem isOk_spec {α : Type u} {x : Result α} {p : α → Prop} (h : WP.spec x p) : IsOk x := by
  cases x with
  | ret a => exact ⟨a, rfl⟩
  | vis e k => simp at h
  | div => simp at h

theorem isOk_add {ty : UScalarTy} {a b : UScalar ty} (less : a.val + b.val ≤ UScalar.max ty) : IsOk (a + b) := by
  exact isOk_spec (UScalar.add_spec less)

theorem isOk_sub {ty : UScalarTy} {a b : UScalar ty} (less : b.val ≤ a.val) : IsOk (a - b) := by
  exact isOk_spec (UScalar.sub_spec less)

theorem isOk_index {T : Type} {v : alloc.vec.Vec T} {i : Std.Usize} (less : i.val < v.val.length) :
    IsOk (alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice T) v i) := by
  simp only [alloc.vec.Vec.index, core.slice.index.Usize.index, Slice.index_usize]
  split
  · rename_i h; exact absurd h (by simpa [alloc.vec.Vec.val] using less)
  · simp

theorem isOk_slice_index {T : Type} {s : Slice T} {i : Std.Usize} (less : i.val < s.val.length) : IsOk (Slice.index_usize s i) := by
  simp only [Slice.index_usize]
  split
  · rename_i h; exact absurd h (by simpa using less)
  · simp

theorem length_le {T : Type} (v : alloc.vec.Vec T) : v.val.length ≤ Usize.max := v.property
theorem slice_length_le {T : Type} (s : Slice T) : s.val.length ≤ Usize.max := s.property

/-- Every clone returns. -/
def ClonesOk {T : Type} (inst : core.clone.Clone T) : Prop := ∀ a, IsOk (inst.clone a)

theorem isOk_mapM {T U : Type} {f : T → Result U} (h : ∀ a, IsOk (f a)) : ∀ l : List T, IsOk (l.mapM f)
  | [] => by simp [pure]
  | a :: l => by
    rw [List.mapM_cons]
    exact isOk_bind (h a) fun _ _ => isOk_bind (isOk_mapM h l) fun _ _ => by simp [pure]

theorem isOk_vec_clone {T : Type} {inst : core.clone.Clone T} (h : ClonesOk inst) (v : alloc.vec.Vec T) : IsOk (alloc.vec.CloneVec.clone inst v) := by
  have all : ∀ l : List T, IsOk (List.mapM_with_length inst.clone l) := by
    intro l
    induction l with
    | nil => exact ⟨_, rfl⟩
    | cons a l ih =>
      simp only [List.mapM_with_length, bind_tc_eq]
      exact isOk_bind ih fun _ _ => isOk_bind (h a) fun _ _ => ⟨_, rfl⟩
  simp only [alloc.vec.CloneVec.clone, Slice.clone, List.clone, bind_tc_eq]
  exact isOk_bind (isOk_bind (all _) fun _ _ => by simp) fun _ _ => by simp

theorem isOk_key_clone (k : key_rs.Key) : IsOk (key_rs.Key.Insts.CoreCloneClone.clone k) := by
  simp only [key_rs.Key.Insts.CoreCloneClone.clone]
  exact isOk_bind (isOk_vec_clone (fun a => ⟨a, rfl⟩) k) fun _ _ => by simp

theorem isOk_key_eq (a b : key_rs.Key) : IsOk (key_rs.Key.Insts.CoreCmpPartialEqKey.eq a b) := by
  unfold key_rs.Key.Insts.CoreCmpPartialEqKey.eq alloc.vec.partial_eq.PartialEqVec.eq
  have all : ∀ l : List (String × String), IsOk (List.allM (fun (x, y) => alloc.string.String.Insts.CoreCmpPartialEqString.eq x y) l) := by
    intro l
    induction l with
    | nil => simp [pure]
    | cons a l ih =>
      simp only [List.allM, bind_tc_eq, alloc.string.String.Insts.CoreCmpPartialEqString.eq]
      refine isOk_bind (by simp) fun r _ => ?_
      cases r
      · exact ⟨_, rfl⟩
      · exact ih
  split
  · exact all _
  · simp

theorem isOk_starts_with (key p : key_rs.Key) : IsOk (key_rs.Key.starts_with key p) := by
  unfold key_rs.Key.starts_with
  simp only
  split
  · simp
  · rename_i longer
    have longer : p.val.length ≤ key.val.length := by simpa using longer
    refine isOk_loop (fun _ => True) (fun i => p.val.length - i.val) trivial (fun i _ => ?_) fun i i' _ step => ⟨trivial, ?_⟩
    all_goals simp only [key_rs.Key.starts_with_loop.body] at *
    · split
      · rename_i less
        have less : i.val < p.val.length := by simpa using less
        refine isOk_bind (isOk_index less) fun a _ => isOk_bind (isOk_index (by omega)) fun b _ => isOk_bind ?_ fun r _ => ?_
        · simp [core.cmp.PartialEq.ne.trait_default, core.cmp.PartialEq.ne.default, alloc.string.String.Insts.CoreCmpPartialEqString.eq]
        · split
          · simp
          · refine isOk_bind (isOk_add ?_) fun _ _ => by simp
            have := length_le p; simp [UScalar.max_USize_eq]; omega
      · simp
    · split at step
      · rename_i less
        have less : i.val < p.val.length := by simpa using less
        simp only [bind_ok_iff] at step
        obtain ⟨_, _, _, _, r, _, step⟩ := step
        split at step
        · simp at step
        · simp only [bind_ok_iff, ok.injEq] at step
          obtain ⟨j, added, step⟩ := step
          cases step
          have := add_ok added
          rw [show (1#usize : Std.Usize).val = 1 from rfl] at this
          omega
      · simp at step

theorem isOk_position_lt (a b : key_rs.Position) : IsOk (core.cmp.PartialOrd.lt.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition a b) := by
  simp [core.cmp.PartialOrd.lt.trait_default, core.cmp.PartialOrd.lt.default, core.cmp.PartialOrd.lt_body,
    key_rs.Position.Insts.CoreCmpPartialOrdPosition.partial_cmp, key_rs.Position.Insts.CoreCmpOrd.cmp]

theorem isOk_position_max (a b : key_rs.Position) : IsOk (core.cmp.Ord.max.trait_default key_rs.Position.Insts.CoreCmpOrd a b) := by
  simp only [core.cmp.Ord.max.trait_default, core.cmp.Ord.max.default, core.cmp.Ord.max_body]
  exact isOk_bind (isOk_position_lt _ _) fun _ _ => by split <;> simp

theorem isOk_position_min (a b : key_rs.Position) : IsOk (core.cmp.Ord.min.trait_default key_rs.Position.Insts.CoreCmpOrd a b) := by
  simp only [core.cmp.Ord.min.trait_default, core.cmp.Ord.min.default, core.cmp.Ord.min_body]
  exact isOk_bind (isOk_position_lt _ _) fun _ _ => by split <;> simp

/-! ## Loops over a slice -/

/-- A call returns a result that fulfils `Q`. -/
def Yields {α : Type u} (x : Result α) (Q : α → Prop) : Prop := ∃ a, x = ok a ∧ Q a

@[simp] theorem yields_ok {α : Type u} {a : α} {Q : α → Prop} : Yields (ok a) Q ↔ Q a := by
  constructor
  · rintro ⟨b, h, holds⟩; rw [ok.injEq] at h; exact h ▸ holds
  · exact fun h => ⟨a, rfl, h⟩

theorem yields_bind {α : Type u} {β : Type v} {x : Result α} {f : α → Result β} {Q : β → Prop} (h : IsOk x) (rest : ∀ a, x = ok a → Yields (f a) Q) :
    Yields (Std.bind x f) Q := by
  obtain ⟨a, h⟩ := h
  obtain ⟨b, h', holds⟩ := rest a h
  exact ⟨b, bind_ok_iff.2 ⟨a, h, h'⟩, holds⟩

/-- What a round leaves for the next one, if there is one. -/
def Next {S β : Type} (P : S → Prop) : ControlFlow S β → Prop
  | .cont s => P s
  | .done _ => True

/-- `isOk_loop` for a body whose rounds return and keep `P` for the same reason. -/
theorem isOk_loop' {S β : Type} {body : S → Result (ControlFlow S β)} {s : S} (P : S → Prop) (measure : S → Nat) (start : P s)
    (round : ∀ s, P s → Yields (body s) (Next fun s' => P s' ∧ measure s' < measure s)) : IsOk (loop body s) := by
  refine isOk_loop P measure start (fun s holds => let ⟨a, h, _⟩ := round s holds; ⟨a, h⟩) fun s s' holds step => ?_
  obtain ⟨a, h, next⟩ := round s holds
  rw [step, ok.injEq] at h
  subst h; exact next

/-- What a loop yields if each round keeps `P`, or ends with `Q`. -/
theorem yields_loop {S β : Type} {body : S → Result (ControlFlow S β)} {s : S} (P : S → Prop) (Q : β → Prop) (measure : S → Nat) (start : P s)
    (round : ∀ s, P s → Yields (body s) fun x => match x with | .cont s' => P s' ∧ measure s' < measure s | .done r => Q r) : Yields (loop body s) Q := by
  obtain ⟨r, h⟩ := isOk_loop' P measure start fun s holds => by
    obtain ⟨x, h, next⟩ := round s holds
    refine ⟨x, h, ?_⟩
    cases x with
    | cont => exact next
    | done => trivial
  refine ⟨r, h, loop_rule h P Q measure start fun s x holds step => ?_⟩
  obtain ⟨x', h, next⟩ := round s holds
  rw [step, ok.injEq] at h
  subst h; exact next

theorem yields_seq {α : Type u} {β : Type v} {x : Result α} {f : α → Result β} {P : α → Prop} {Q : β → Prop} (h : Yields x P)
    (rest : ∀ a, P a → Yields (f a) Q) : Yields (Std.bind x f) Q := by
  obtain ⟨a, h, holds⟩ := h
  obtain ⟨b, h', holds'⟩ := rest a holds
  exact ⟨b, bind_ok_iff.2 ⟨a, h, h'⟩, holds'⟩

theorem next_nil {T : Type} {iter : core.slice.iter.Iter T} (h : rest iter = []) :
    ∃ iter', core.slice.iter.IteratorSliceIter.next iter = ok (none, iter') := by
  obtain ⟨⟨o, iter'⟩, called⟩ := isOk_next iter
  have ⟨head, _⟩ := next_ok called
  rw [h] at head; exact ⟨iter', by rw [called, head]; rfl⟩

theorem next_cons {T : Type} {iter : core.slice.iter.Iter T} {a : T} {l : List T} (h : rest iter = a :: l) :
    ∃ iter', core.slice.iter.IteratorSliceIter.next iter = ok (some a, iter') ∧ rest iter' = l := by
  obtain ⟨⟨o, iter'⟩, called⟩ := isOk_next iter
  have ⟨head, tail⟩ := next_ok called
  rw [h] at head tail; exact ⟨iter', by rw [called, head]; rfl, tail⟩

/-- A loop over the elements of a slice returns if each round does. `P` holds of the elements that remain. -/
theorem isOk_over {T S β : Type} {body : core.slice.iter.Iter T × S → Result (ControlFlow (core.slice.iter.Iter T × S) β)}
    {iter : core.slice.iter.Iter T} {s : S} (P : List T → S → Prop) (start : P (rest iter) s)
    (last : ∀ iter iter' s, core.slice.iter.IteratorSliceIter.next iter = ok (none, iter') → P [] s → Yields (body (iter, s)) (Next fun _ => False))
    (round : ∀ iter iter' s a l, core.slice.iter.IteratorSliceIter.next iter = ok (some a, iter') → P (a :: l) s →
      Yields (body (iter, s)) (Next fun (next, s') => next = iter' ∧ P l s')) : IsOk (loop body (iter, s)) := by
  refine isOk_loop' (fun s => P (rest s.1) s.2) (fun s => (rest s.1).length) start fun (iter, s) holds => ?_
  cases remaining : rest iter with
  | nil =>
    obtain ⟨iter', called⟩ := next_nil remaining
    obtain ⟨x, h, next⟩ := last iter iter' s called (remaining ▸ holds)
    refine ⟨x, h, ?_⟩
    cases x with
    | cont => exact next.elim
    | done => trivial
  | cons a l =>
    obtain ⟨iter', called, tail⟩ := next_cons remaining
    obtain ⟨x, h, next⟩ := round iter iter' s a l called (remaining ▸ holds)
    refine ⟨x, h, ?_⟩
    cases x with
    | cont s' => obtain ⟨equal, holds⟩ := next; exact ⟨by rw [equal, tail]; exact holds, by simp [equal, tail]⟩
    | done => trivial

/-! ## Order, maps and sets -/

/-- Every comparison returns. -/
def CmpOk {T : Type} (inst : core.cmp.Ord T) : Prop := ∀ a b, IsOk (inst.cmp a b)

theorem isOk_compareLists {T : Type} {cmp : T → T → Result Ordering} (h : ∀ a b, IsOk (cmp a b)) : ∀ a b, IsOk (compareLists cmp a b)
  | [], [] => by simp [compareLists]
  | [], _ :: _ => by simp [compareLists]
  | _ :: _, [] => by simp [compareLists]
  | a :: l, b :: l' => by
    simp only [compareLists]
    refine isOk_bind (h a b) fun order _ => ?_
    split
    · exact isOk_compareLists h l l'
    · simp

theorem cmpOk_key : CmpOk key_rs.Key.Insts.CoreCmpOrd   := fun _ _ => isOk_compareLists (fun _ _ => ⟨_, rfl⟩) _ _
theorem cmpOk_position : CmpOk key_rs.Position.Insts.CoreCmpOrd := fun _ _ => ⟨_, rfl⟩
theorem cmpOk_blob : CmpOk (Array.Insts.CoreCmpOrd 32#usize core.cmp.OrdU8)   := fun _ _ => isOk_compareLists (fun _ _ => ⟨_, rfl⟩) _ _
theorem cmpOk_shared : CmpOk (Shared0A.Insts.CoreCmpOrd key_rs.Key.Insts.CoreCmpOrd) := cmpOk_key

section
variable {K V Q : Type}

theorem isOk_insertEntry {cmp : K → K → Result Ordering} (h : ∀ a b, IsOk (cmp a b)) (k : K) (v : V) : ∀ entries, IsOk (insertEntry cmp k v entries)
  | [] => by simp [insertEntry]
  | (k', v') :: entries => by
    simp only [insertEntry]
    refine isOk_bind (h k k') fun order _ => ?_
    split
    · simp
    · simp
    · exact isOk_bind (isOk_insertEntry h k v entries) fun _ _ => ⟨_, rfl⟩

theorem isOk_removeEntry {cmp : K → Result Ordering} (h : ∀ a, IsOk (cmp a)) : ∀ entries : List (K × V), IsOk (removeEntry cmp entries)
  | [] => by simp [removeEntry]
  | (k', v') :: entries => by
    simp only [removeEntry]
    refine isOk_bind (h k') fun order _ => ?_
    split
    · simp
    · exact isOk_bind (isOk_removeEntry h entries) fun _ _ => ⟨_, rfl⟩

theorem isOk_findEntry {cmp : K → Result Ordering} (h : ∀ a, IsOk (cmp a)) : ∀ entries : List (K × V), IsOk (findEntry cmp entries)
  | [] => by simp [findEntry]
  | (k', v') :: entries => by
    simp only [findEntry]
    refine isOk_bind (h k') fun order _ => ?_
    split
    · simp
    · exact isOk_findEntry h entries

theorem isOk_borrowed {inst : core.cmp.Ord Q} (h : CmpOk inst) {borrow : core.borrow.Borrow K Q} (h' : ∀ k, IsOk (borrow.borrow k)) (a : Q) (k : K) :
    IsOk (borrowed inst.cmp borrow a k) := by
  simp only [borrowed]; exact isOk_bind (h' k) fun _ _ => h _ _

variable {alloc_ : core.alloc.AllocatorClone alloc.alloc.Global} {ord : core.cmp.Ord K} {inst : core.cmp.Ord Q} {borrow : core.borrow.Borrow K Q}

theorem isOk_map_insert (h : CmpOk ord) (map : alloc.collections.btree.map.BTreeMap K V alloc.alloc.Global) (k : K) (v : V) :
    IsOk (alloc.collections.btree.map.BTreeMap.insert alloc_ ord map k v) := by
  simp only [alloc.collections.btree.map.BTreeMap.insert]
  exact isOk_bind (isOk_insertEntry h k v _) fun _ _ => ⟨_, rfl⟩

theorem isOk_map_remove (h : CmpOk inst) (h' : ∀ k, IsOk (borrow.borrow k)) (map : alloc.collections.btree.map.BTreeMap K V alloc.alloc.Global) (k : Q) :
    IsOk (alloc.collections.btree.map.BTreeMap.remove alloc_ borrow ord inst map k) := by
  simp only [alloc.collections.btree.map.BTreeMap.remove]
  exact isOk_bind (isOk_removeEntry (isOk_borrowed h h' k) _) fun _ _ => ⟨_, rfl⟩

theorem isOk_map_get (h : CmpOk inst) (h' : ∀ k, IsOk (borrow.borrow k)) (map : alloc.collections.btree.map.BTreeMap K V alloc.alloc.Global) (k : Q) :
    IsOk (alloc.collections.btree.map.BTreeMap.get alloc_ borrow ord inst map k) := isOk_findEntry (isOk_borrowed h h' k) _

theorem isOk_map_contains (h : CmpOk inst) (h' : ∀ k, IsOk (borrow.borrow k)) (map : alloc.collections.btree.map.BTreeMap K V alloc.alloc.Global) (k : Q) :
    IsOk (alloc.collections.btree.map.BTreeMap.contains_key alloc_ borrow ord inst map k) := by
  simp only [alloc.collections.btree.map.BTreeMap.contains_key]
  exact isOk_bind (isOk_findEntry (isOk_borrowed h h' k) _) fun _ _ => ⟨_, rfl⟩

theorem isOk_set_insert (h : CmpOk ord) (set : alloc.collections.btree.set.BTreeSet K alloc.alloc.Global) (k : K) :
    IsOk (alloc.collections.btree.set.BTreeSet.insert alloc_ ord set k) := by
  simp only [alloc.collections.btree.set.BTreeSet.insert]
  exact isOk_bind (isOk_insertEntry h k () _) fun _ _ => ⟨_, rfl⟩

theorem isOk_set_remove (h : CmpOk inst) (h' : ∀ k, IsOk (borrow.borrow k)) (set : alloc.collections.btree.set.BTreeSet K alloc.alloc.Global) (k : Q) :
    IsOk (alloc.collections.btree.set.BTreeSet.remove alloc_ borrow ord inst set k) := by
  simp only [alloc.collections.btree.set.BTreeSet.remove]
  exact isOk_bind (isOk_removeEntry (isOk_borrowed h h' k) _) fun _ _ => ⟨_, rfl⟩

theorem isOk_set_contains (h : CmpOk inst) (h' : ∀ k, IsOk (borrow.borrow k)) (set : alloc.collections.btree.set.BTreeSet K alloc.alloc.Global) (k : Q) :
    IsOk (alloc.collections.btree.set.BTreeSet.contains alloc_ borrow ord inst set k) := by
  simp only [alloc.collections.btree.set.BTreeSet.contains]
  exact isOk_bind (isOk_findEntry (isOk_borrowed h h' k) _) fun _ _ => ⟨_, rfl⟩
end

theorem isOk_filterM {T : Type} {f : T → Result Bool} (h : ∀ a, IsOk (f a)) (l : List T) : IsOk (l.filterM f) := by
  suffices ∀ l done : List T, IsOk (l.filterAuxM f done) from isOk_bind (this l []) fun _ _ => ⟨_, rfl⟩
  intro l
  induction l with
  | nil => exact fun _ => ⟨_, rfl⟩
  | cons a l ih => exact fun _ => isOk_bind (h a) fun _ _ => ih _

theorem isOk_map_range {V : Type} {alloc_ : core.alloc.AllocatorClone alloc.alloc.Global} (map : alloc.collections.btree.map.BTreeMap key_rs.Key V alloc.alloc.Global)
    (k : key_rs.Key) : IsOk (alloc.collections.btree.map.BTreeMap.range alloc_ key_rs.Key.Insts.CoreCmpOrd (core.borrow.Borrow.Blanket key_rs.Key)
      key_rs.Key.Insts.CoreCmpOrd (core.ops.range.RangeFrom.Insts.CoreOpsRangeRangeBounds key_rs.Key) map { start := k }) := by
  refine isOk_bind ⟨_, rfl⟩ fun _ start => isOk_bind ⟨_, rfl⟩ fun _ «end» => ?_
  cases Result.ok_injective start; cases Result.ok_injective «end»
  refine isOk_bind (isOk_filterM (fun entry => isOk_bind ⟨_, rfl⟩ fun k' _ => ?_) _) fun _ _ => ⟨_, rfl⟩
  simp only [isInside]
  exact isOk_bind (isOk_bind (cmpOk_key _ _) fun _ _ => by simp) fun _ _ => isOk_bind (by simp) fun _ _ => by simp

/-! ## Tactics

`returns` proves that a call returns whose parts do. `yields` does it for the round of a loop, and leaves what the next round needs. -/

syntax "returns_step" : tactic
macro_rules | `(tactic| returns_step) => `(tactic| first
  | exact isOk_ok _
  | assumption
  | exact ⟨_, rfl⟩
  | exact isOk_next _ | exact isOk_key_clone _ | exact isOk_key_eq _ _ | exact isOk_starts_with _ _
  | exact isOk_position_lt _ _
  | exact isOk_set_insert cmpOk_position _ _ | exact isOk_set_insert cmpOk_shared _ _ | exact isOk_set_insert cmpOk_blob _ _
  | exact isOk_map_insert cmpOk_key _ _ _ | exact isOk_map_insert cmpOk_blob _ _ _
  | exact isOk_map_remove cmpOk_key (fun _ => ⟨_, rfl⟩) _ _ | exact isOk_map_remove cmpOk_blob (fun _ => ⟨_, rfl⟩) _ _
  | exact isOk_map_get cmpOk_position (fun _ => ⟨_, rfl⟩) _ _ | exact isOk_map_contains cmpOk_blob (fun _ => ⟨_, rfl⟩) _ _
  | exact isOk_set_contains cmpOk_position (fun _ => ⟨_, rfl⟩) _ _ | exact isOk_set_contains cmpOk_key (fun _ => ⟨_, rfl⟩) _ _
  | exact isOk_set_remove cmpOk_blob (fun _ => ⟨_, rfl⟩) _ _)

macro "returns" : tactic => `(tactic| repeat' first | returns_step | refine isOk_bind ?_ fun _ _ => ?_ | split)
macro "yields" : tactic => `(tactic| repeat' first | refine yields_ok.2 ?_ | refine yields_bind (by returns) fun _ _ => ?_ | split)

end Locket.Code
