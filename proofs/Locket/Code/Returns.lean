import Locket.Code.App

/-!
# The functions return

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

/-! ## `App` -/

/-- The number of the types of an app. A handler takes 72 bytes, so no memory of a computer with 64 bits contains more. -/
def HandlersFit (self : app.App) : Prop := 3 * self.handlers.val.length + 1 ≤ Usize.max

theorem isOk_state {self : app.App} (fit : HandlersFit self) : IsOk (app.App.state self) := by
  unfold HandlersFit at fit
  simp only [app.App.state]
  refine isOk_bind (isOk_key_clone _) fun k _ => isOk_bind (isOk_push _ (by simp [alloc.vec.Vec.new]; omega)) fun keys pushed =>
    isOk_bind ⟨_, rfl⟩ fun iter started => ?_
  refine isOk_over (fun l keys => keys.val.length + 2 * l.length ≤ Usize.max) ?_ (fun iter iter' keys called _ => ?_) fun iter iter' keys a l called less => ?_
  · rw [iter_vec_ok started, push_ok pushed]; simp [alloc.vec.Vec.new]; omega
  · simp [app.App.state_loop.body, called, Next]
  · simp only [List.length_cons] at less
    simp only [app.App.state_loop.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_key_clone _) fun _ _ => yields_bind (isOk_push _ (by omega)) fun keys' pushed => yields_bind (isOk_key_clone _) fun _ _ =>
      yields_bind (isOk_push _ (by rw [push_ok pushed]; simp; omega)) fun keys'' pushed' => yields_ok.2 ⟨rfl, ?_⟩
    rw [push_ok pushed', push_ok pushed]; simp; omega

theorem isOk_prefixes {self : app.App} (fit : HandlersFit self) : IsOk (app.App.prefixes self) := by
  simp only [app.App.prefixes]
  refine isOk_bind (isOk_state fit) fun keys state => isOk_bind ⟨_, rfl⟩ fun iter started => ?_
  refine isOk_over (fun l keys => keys.val.length + l.length ≤ Usize.max) ?_ (fun iter iter' keys called _ => ?_) fun iter iter' keys a l called less => ?_
  · unfold HandlersFit at fit
    have : ∀ l : List app.Handler, (l.flatMap fun handler => [handler.handled, handler.failed]).length = 2 * l.length := by
      intro l; induction l with
      | nil => rfl
      | cons a l ih => simp [ih]; omega
    rw [iter_vec_ok started, state_ok state]; simp only [List.length_cons, this]; omega
  · simp [app.App.prefixes_loop.body, called, Next]
  · simp only [List.length_cons] at less
    simp only [app.App.prefixes_loop.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_key_clone _) fun _ _ => yields_bind (isOk_push _ (by omega)) fun keys' pushed => yields_ok.2 ⟨rfl, ?_⟩
    rw [push_ok pushed]; simp; omega

theorem isOk_is_current (self : app.App) (state : Slice app.Event) : IsOk (app.App.is_current self state) := by
  simp only [app.App.is_current]
  refine isOk_bind ⟨_, rfl⟩ fun iter started => isOk_bind ?_ fun (isCurrent, failed) _ => ?_
  · refine isOk_over (fun _ _ => True) trivial (fun iter iter' s called _ => ?_) fun iter iter' s a l called _ => ?_
    · simp [app.App.is_current_loop.body, called, Next]
    · simp only [app.App.is_current_loop.body, called, bind_ok, uncurry_apply_pair, key_rs.Position.Insts.CoreCmpPartialEqPosition.eq]
      split
      · simp [Next]
      · split <;> simp [Next]
  · simp only [uncurry_apply_pair]; split <;> simp

theorem isOk_position (state : Slice app.Event) (handled : key_rs.Key) : IsOk (app.position state handled) := by
  simp only [app.position]
  refine isOk_bind ⟨_, rfl⟩ fun iter started => ?_
  refine isOk_loop' (fun _ => True) (fun iter => (rest iter).length) trivial fun iter _ => ?_
  cases remaining : rest iter with
  | nil => obtain ⟨iter', called⟩ := next_nil remaining; simp [app.position_loop.body, called, Next]
  | cons a l =>
    obtain ⟨iter', called, tail⟩ := next_cons remaining
    simp only [app.position_loop.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_key_eq _ _) fun b _ => ?_
    split <;> simp [Next, tail]

theorem isOk_handled (self : app.App) (state : Slice app.Event) : IsOk (app.App.handled self state) := by
  simp only [app.App.handled]
  refine isOk_bind ⟨_, rfl⟩ fun iter started => ?_
  refine isOk_over (fun l handled => handled.val.length + l.length ≤ Usize.max) ?_ (fun iter iter' keys called _ => ?_) fun iter iter' keys a l called less => ?_
  · rw [iter_vec_ok started]; simp [alloc.vec.Vec.new]
  · simp [app.App.handled_loop.body, called, Next]
  · simp only [List.length_cons] at less
    simp only [app.App.handled_loop.body, called, bind_ok, uncurry_apply_pair]
    refine yields_bind (isOk_position _ _) fun o _ => ?_
    cases o with
    | none => simp [core.option.Option.Insts.CoreOpsTry_traitTry.branch, core.option.Option.Insts.CoreOpsTry_traitFromResidualOptionNever.from_residual, Next]
    | some position =>
      simp only [core.option.Option.Insts.CoreOpsTry_traitTry.branch, bind_ok]
      refine yields_bind (isOk_push _ (by omega)) fun _ pushed => yields_ok.2 ⟨rfl, ?_⟩
      rw [push_ok pushed]; simp; omega

theorem isOk_handler {self : app.App} (event : app.Event) {handled : Slice key_rs.Position} (length : handled.val.length = self.handlers.val.length) :
    IsOk (app.App.handler self event handled) := by
  refine isOk_loop' (fun _ => True) (fun index => self.handlers.val.length - index.val) trivial fun index _ => ?_
  simp only [app.App.handler_loop.body]
  split
  · rename_i less
    have less : index.val < self.handlers.val.length := by simpa using less
    have next : Yields (index + 1#usize) fun index' => self.handlers.val.length - index'.val < self.handlers.val.length - index.val := by
      obtain ⟨index', added⟩ := isOk_add (a := index) (b := 1#usize) (by have := length_le self.handlers; simp [UScalar.max_USize_eq]; omega)
      refine ⟨index', added, ?_⟩
      have := add_ok added; rw [show (1#usize : Std.Usize).val = 1 from rfl] at this; omega
    obtain ⟨index', added, less'⟩ := next
    refine yields_bind (isOk_slice_index (by omega)) fun _ _ => yields_bind (isOk_position_lt _ _) fun _ _ => ?_
    split
    · refine yields_bind (isOk_index less) fun _ _ => yields_bind (isOk_starts_with _ _) fun _ _ => ?_
      split
      · simp [Next]
      · simp [added, Next, less']
    · simp [added, Next, less']
  · simp [Next]

/-- `next` returns, whatever its arguments are. -/
theorem isOk_app_next (self : app.App) (state events : Slice app.Event) (read : key_rs.Position) : IsOk (app.App.next self state events read) := by
  simp only [app.App.next]
  refine isOk_bind (by simp [alloc.vec.Vec.is_empty]) fun b empty => ?_
  split
  · simp
  rename_i some'
  refine isOk_bind (isOk_is_current _ _) fun b _ => ?_
  split
  · refine isOk_bind (isOk_handled _ _) fun o called => ?_
    cases o with
    | none => simp
    | some handled =>
      have length : handled.val.length = self.handlers.val.length := by
        have := congrArg List.length ((handled_ok called).1 _ rfl); simpa [eq_comm] using this
      have positive : 0 < self.handlers.val.length := by
        rcases Nat.eq_zero_or_pos self.handlers.val.length with none | some''
        · refine absurd ?_ some'
          simp only [alloc.vec.Vec.is_empty, ok.injEq] at empty
          rw [← empty]; simpa using none
        · exact some''
      refine isOk_bind (isOk_index (by rw [length]; simpa using positive)) fun first _ => isOk_bind ⟨_, rfl⟩ fun iter started => isOk_bind ?_ fun first' _ => ?_
      · refine isOk_over (fun _ _ => True) trivial (fun iter iter' s called _ => ?_) fun iter iter' s a l called _ => ?_
        · simp [app.App.next_loop0.body, called, Next]
        · simp only [app.App.next_loop0.body, called, bind_ok, uncurry_apply_pair]
          exact yields_bind (isOk_position_min _ _) fun _ _ => yields_ok.2 ⟨rfl, trivial⟩
      · refine isOk_loop' (fun _ => True) (fun index => events.val.length - index.val) trivial fun index _ => ?_
        simp only [app.App.next_loop1.body]
        split
        · rename_i less
          have less : index.val < events.val.length := by simpa using less
          refine yields_bind (isOk_slice_index less) fun _ _ => yields_bind (isOk_handler _ (by rw [deref_ok]; exact length)) fun o _ => ?_
          cases o with
          | none =>
            obtain ⟨index', added⟩ := isOk_add (a := index) (b := 1#usize) (by have := slice_length_le events; simp [UScalar.max_USize_eq]; omega)
            have := add_ok added; rw [show (1#usize : Std.Usize).val = 1 from rfl] at this
            simp [added, Next]; omega
          | some => simp [Next]
        · exact yields_bind (isOk_position_max _ _) fun _ _ => by simp [Next]
  · simp

end Locket.Code
