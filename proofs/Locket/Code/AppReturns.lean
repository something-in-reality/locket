import Locket.Code.App
import Locket.Code.Returns

/-!
# The functions of an app return
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result ControlFlow locket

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
