import Locket.App
import Locket.Code.Refines

/-!
# `App::next`

What the functions of `crates/protocol/src/app.rs` return. By `next_call`, a host that does what `next` returns performs the
transaction `call` of the specification.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (Loaded)

/-- The position that an event of a `handled` key contains. -/
def positionOf (event : Event × Nat) : Option Nat :=
  if event.1.key.head? = some "handled" then
    match event.1.value with | some (.position position) => some position | some .start => some event.2 | _ => none
  else none

/-- The events that a caller has read, as `next` receives them. -/
def IsView (view : Slice app.Event) (events : Log) : Prop :=
  view.val.map (fun event => (event.key.val, event.position.val, event.handled.map (·.val))) =
    events.map fun event => (event.1.key, event.2, positionOf event)

/-- An app of the code is one that a host has loaded. -/
structure IsApp (a : app.App) (loaded : Loaded) : Prop where
  key : a.key.val = ["configuration"]
  configuration : a.configuration.val = loaded.configuration
  handlers : a.handlers.val.map (fun handler => (handler.events.val, handler.handled.val, handler.failed.val)) =
    loaded.app.handles.map fun type => (received loaded.name type, ["handled", loaded.name] ++ type, ["failed", loaded.name] ++ type)

/-- A loop over the elements of a list: `P` holds of those that it has gone through. -/
theorem over_ok {T S β : Type} {list : List T} {body : core.slice.iter.Iter T × S → Result (ControlFlow (core.slice.iter.Iter T × S) β)}
    {iter : core.slice.iter.Iter T} {s : S} {r : β} (h : loop body (iter, s) = ok r) (started : rest iter = list)
    (P : List T → S → Prop) (Q : β → Prop) (start : P [] s)
    (last : ∀ iter s r, rest iter = [] → P list s → body (iter, s) = ok r → ∃ b, r = .done b ∧ Q b)
    (round : ∀ iter s r done a l, rest iter = a :: l → list = done ++ a :: l → P done s → body (iter, s) = ok r →
      match r with | .cont (iter', s') => rest iter' = l ∧ P (done ++ [a]) s' | .done b => Q b) : Q r := by
  refine loop_rule h (fun (iter, s) => ∃ done, list = done ++ rest iter ∧ P done s) Q (fun s => (rest s.1).length)
    ⟨[], started.symm, start⟩ fun (iter, s) x ⟨done, split, holds⟩ step => ?_
  cases remaining : rest iter with
  | nil =>
    rw [remaining, List.append_nil] at split
    obtain ⟨b, rfl, h⟩ := last iter s x remaining (split ▸ holds) step
    exact h
  | cons a l =>
    have := round iter s x done a l remaining (remaining ▸ split) holds step
    cases x with
    | cont s' => exact ⟨⟨done ++ [a], by rw [split, remaining, this.1]; simp, this.2⟩, by simp only [this.1]; simp⟩
    | done b => exact this

/-! ## `state` and `prefixes` -/

theorem state_ok {self : app.App} {keys : alloc.vec.Vec key_rs.Key} (h : app.App.state self = ok keys) :
    keys.val = self.key :: self.handlers.val.flatMap fun handler => [handler.handled, handler.failed] := by
  simp only [app.App.state, bind_ok_iff] at h
  obtain ⟨k, copied, keys', pushed, iter, started, h⟩ := h
  cases key_clone_ok copied
  have first := push_ok pushed
  refine over_ok h (iter_vec_ok started) (fun done keys => keys.val = self.key :: done.flatMap fun handler => [handler.handled, handler.failed])
    (fun keys => keys.val = _) (by simpa [alloc.vec.Vec.new] using first) (fun iter keys r empty same step => ?_)
    fun iter keys r done a l remaining split same step => ?_
  all_goals
    simp only [app.App.state_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨o, next, called, step⟩ := step
    have ⟨head, tail⟩ := next_ok called
  · rw [empty] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    exact ⟨_, step.symm, same⟩
  · rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff, ok.injEq] at step
    obtain ⟨k, copied, keys', pushed, k', copied', keys'', pushed', rfl⟩ := step
    cases key_clone_ok copied; cases key_clone_ok copied'
    refine ⟨tail, ?_⟩
    rw [push_ok pushed', push_ok pushed, same]; simp

theorem prefixes_ok {self : app.App} {keys : alloc.vec.Vec key_rs.Key} (h : app.App.prefixes self = ok keys) :
    keys.val = self.key :: (self.handlers.val.flatMap fun handler => [handler.handled, handler.failed]) ++ self.handlers.val.map (·.events) := by
  simp only [app.App.prefixes, bind_ok_iff] at h
  obtain ⟨keys', state, iter, started, h⟩ := h
  have state := state_ok state
  refine over_ok h (iter_vec_ok started) (fun done keys => keys.val = keys'.val ++ done.map (·.events))
    (fun keys => keys.val = _) (by simp) (fun iter keys r empty same step => ?_) fun iter keys r done a l remaining split same step => ?_
  all_goals
    simp only [app.App.prefixes_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨o, next, called, step⟩ := step
    have ⟨head, tail⟩ := next_ok called
  · rw [empty] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    exact ⟨_, step.symm, by rw [same, state]⟩
  · rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff, ok.injEq] at step
    obtain ⟨k, copied, keys', pushed, rfl⟩ := step
    cases key_clone_ok copied
    exact ⟨tail, by rw [push_ok pushed, same]; simp⟩

/-! ## `next` -/

theorem is_current_ok {self : app.App} {state : Slice app.Event} {result : Bool} (h : app.App.is_current self state = ok result) :
    result = true ↔ (∃ event ∈ state.val, event.position.val = self.configuration.val) ∧
      ∀ event ∈ state.val, event.handled = none → event.position.val = self.configuration.val := by
  simp only [app.App.is_current, bind_ok_iff, Prod.exists, uncurry_apply_pair] at h
  obtain ⟨iter, started, isCurrent, failed, h, step⟩ := h
  have : (isCurrent = true ↔ ∃ event ∈ state.val, event.position.val = self.configuration.val) ∧
      (failed = true ↔ ∃ event ∈ state.val, event.handled = none ∧ event.position.val ≠ self.configuration.val) := by
    refine over_ok h (iter_ok started) (fun done (isCurrent, failed) => (isCurrent = true ↔ ∃ event ∈ done, event.position.val = self.configuration.val) ∧
      (failed = true ↔ ∃ event ∈ done, event.handled = none ∧ event.position.val ≠ self.configuration.val))
      (fun r => (r.1 = true ↔ ∃ event ∈ state.val, event.position.val = self.configuration.val) ∧
        (r.2 = true ↔ ∃ event ∈ state.val, event.handled = none ∧ event.position.val ≠ self.configuration.val)) (by simp) (fun iter (isCurrent, failed) r empty same step => ?_) fun iter (isCurrent, failed) r done a l remaining split same step => ?_
    all_goals
      simp only [app.App.is_current_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
      obtain ⟨o, next, called, step⟩ := step
      have ⟨head, tail⟩ := next_ok called
    · rw [empty] at head; subst head
      simp only [List.head?_nil, ok.injEq] at step
      exact ⟨_, step.symm, same⟩
    · rw [remaining] at head tail; subst head
      simp only [List.head?_cons, bind_ok_iff] at step
      obtain ⟨b, equal, step⟩ := step
      have equal := position_eq_ok equal
      split at step
      · rename_i holds
        rw [holds] at equal
        have equal := of_decide_eq_true equal.symm
        simp only [ok.injEq] at step; subst step
        refine ⟨tail, ?_, ?_⟩
        · simp [equal]
        · rw [same.2]; simp [equal]
      · rename_i other
        have equal : a.position.val ≠ self.configuration.val := by simpa [other] using equal
        split at step
        all_goals
          rename_i handled
          simp only [ok.injEq] at step; subst step
          refine ⟨tail, by rw [same.1]; simp [equal], ?_⟩
          have : a.handled = none ↔ core.option.Option.is_none a.handled = true := by cases a.handled <;> simp
          simp only [List.mem_append, List.mem_singleton, or_and_right, exists_or, exists_eq_left, this, handled, ← same.2]
          simp [equal]
  split at step <;> simp only [ok.injEq] at step <;> subst step
  · rename_i holds
    rw [and_iff_right (this.1.1 holds)]
    have := this.2
    cases failed <;> simp at this ⊢
    · exact this
    · exact this
  · rename_i other
    simp only [Bool.false_eq_true, false_iff, not_and]
    exact fun h => absurd (this.1.2 h) other

theorem position_ok {state : Slice app.Event} {handled : key_rs.Key} {found : Option key_rs.Position} (h : app.position state handled = ok found) :
    found = (state.val.find? (·.key.val = handled.val)).bind (·.handled) := by
  simp only [app.position, bind_ok_iff] at h
  obtain ⟨iter, started, h⟩ := h
  rw [← iter_ok started]
  refine loop_rule h (fun iter' => (rest iter).find? (·.key.val = handled.val) = (rest iter').find? (·.key.val = handled.val))
    (fun found => found = _) (fun s => (rest s).length) rfl fun iter' x same step => ?_
  simp only [app.position_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_ok called
  cases remaining : rest iter' with
  | nil =>
    rw [remaining] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    subst step; simp only [same, remaining]; rfl
  | cons a l =>
    rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff] at step
    obtain ⟨b, equal, step⟩ := step
    have equal := key_eq_ok equal
    split at step <;> rename_i holds <;> simp only [ok.injEq] at step <;> subst step
    · have : a.key.val = handled.val := by simpa [holds] using equal
      simp [same, remaining, this]
    · have : a.key.val ≠ handled.val := by simpa [holds] using equal
      exact ⟨by simp only [same, remaining, tail]; simp [this], by simp [tail]⟩

/-- The positions of all handlers, unless one is missing. -/
theorem handled_ok {self : app.App} {state : Slice app.Event} {result : Option (alloc.vec.Vec key_rs.Position)}
    (h : app.App.handled self state = ok result) :
    let position := fun handler : app.Handler => (state.val.find? (·.key.val = handler.handled.val)).bind (·.handled)
    (∀ handled, result = some handled → self.handlers.val.map position = handled.val.map some) ∧
      (result = none → ∃ handler ∈ self.handlers.val, position handler = none) := by
  simp only [app.App.handled, bind_ok_iff] at h
  obtain ⟨iter, started, h⟩ := h
  intro position
  refine over_ok h (iter_vec_ok started) (fun done handled => done.map position = handled.val.map some)
    (fun result => (∀ handled, result = some handled → _ = handled.val.map some) ∧ (result = none → _)) (by simp [alloc.vec.Vec.new]) (fun iter handled r empty same step => ?_)
    fun iter handled r done a l remaining split same step => ?_
  all_goals
    simp only [app.App.handled_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨o, next, called, step⟩ := step
    have ⟨head, tail⟩ := next_ok called
  · rw [empty] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    exact ⟨_, step.symm, by rintro handled' h; cases h; exact same, nofun⟩
  · rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff] at step
    obtain ⟨found, called, cf, branch, step⟩ := step
    have found_ : found = position a := position_ok called
    cases found with
    | none =>
      simp only [core.option.Option.Insts.CoreOpsTry_traitTry.branch, ok.injEq] at branch
      subst branch
      simp [core.option.Option.Insts.CoreOpsTry_traitFromResidualOptionNever.from_residual] at step
      subst step
      exact ⟨nofun, fun _ => ⟨a, by rw [split]; simp, found_.symm⟩⟩
    | some place =>
      simp only [core.option.Option.Insts.CoreOpsTry_traitTry.branch, ok.injEq] at branch
      subst branch
      simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨handled', pushed, rfl⟩ := step
      exact ⟨tail, by rw [push_ok pushed]; simp [same, ← found_]⟩

/-- Whether a handler that has the position `handled` handles an event. -/
def Handles (event : app.Event) (handler : app.Handler) (handled : key_rs.Position) : Prop :=
  handled.val < event.position.val ∧ handler.events.val <+: event.key.val

/-- No handler before the index `n` handles the event. -/
def NoneBefore (self : app.App) (handled : List key_rs.Position) (event : app.Event) (n : Nat) : Prop :=
  ∀ i < n, ∀ handler position, self.handlers.val[i]? = some handler → handled[i]? = some position → ¬ Handles event handler position

/-- The handler at an index is the first one that handles the event. -/
def IsFirst (self : app.App) (handled : List key_rs.Position) (event : app.Event) (index : Nat) : Prop :=
  (∃ handler position, self.handlers.val[index]? = some handler ∧ handled[index]? = some position ∧ Handles event handler position) ∧
    NoneBefore self handled event index

theorem slice_index_ok {T : Type} {s : Slice T} {i : Std.Usize} {a : T} (h : Slice.index_usize s i = ok a) : s.val[i.val]? = some a := by
  simp only [Slice.index_usize] at h
  split at h
  · simp at h
  · rename_i equal; simp only [ok.injEq] at h; subst h; exact equal

theorem handler_ok {self : app.App} {event : app.Event} {handled : Slice key_rs.Position} {result : Option Std.Usize}
    (h : app.App.handler self event handled = ok result) :
    (result = none → NoneBefore self handled.val event self.handlers.val.length) ∧
      ∀ index, result = some index → IsFirst self handled.val event index.val := by
  refine loop_rule h (fun index => NoneBefore self handled.val event index.val)
    (fun result => (result = none → NoneBefore self handled.val event self.handlers.val.length) ∧
      ∀ index, result = some index → IsFirst self handled.val event index.val) (fun index => self.handlers.val.length - index.val)
    (by simp [NoneBefore]) fun index x before step => ?_
  simp only [app.App.handler_loop.body] at step
  split at step
  · rename_i less
    have less : index.val < self.handlers.val.length := by simpa using less
    simp only [bind_ok_iff] at step
    obtain ⟨position, found, b, compared, step⟩ := step
    have found := slice_index_ok found
    have compared := position_compares.1 compared
    -- The next round, if this handler does not handle the event.
    have next : ∀ {index' : Std.Usize}, index + 1#usize = ok index' → (∀ handler, self.handlers.val[index.val]? = some handler → ¬ Handles event handler position) →
        NoneBefore self handled.val event index'.val ∧
          self.handlers.val.length - index'.val < self.handlers.val.length - index.val := by
      intro index' added other
      have added := add_ok added
      rw [show (1#usize : Std.Usize).val = 1 from rfl] at added
      refine ⟨fun i less' handler position' h h' => ?_, by omega⟩
      rcases Nat.lt_or_ge i index.val with earlier | later
      · exact before i earlier handler position' h h'
      · cases show i = index.val by omega
        cases found.symm.trans h'
        exact other handler h
    split at step
    · rename_i holds
      rw [holds] at compared
      simp only [bind_ok_iff] at step
      obtain ⟨handler, there, b', starts, step⟩ := step
      have there := index_ok there
      have starts := starts_with_ok starts
      split at step
      · rename_i holds'
        simp only [ok.injEq] at step; subst step
        refine ⟨nofun, ?_⟩
        rintro _ ⟨⟩
        exact ⟨⟨handler, position, there, found, of_decide_eq_true compared.symm, starts.1 holds'⟩, before⟩
      · rename_i other
        simp only [bind_ok_iff, ok.injEq] at step
        obtain ⟨index', added, rfl⟩ := step
        exact next added fun handler' h handles => by cases there.symm.trans h; exact other (starts.2 handles.2)
    · rename_i other
      simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨index', added, rfl⟩ := step
      exact next added fun handler' h handles => other (by rw [compared]; exact decide_eq_true handles.1)
  · rename_i less
    have less : self.handlers.val.length ≤ index.val := by simpa using less
    simp only [ok.injEq] at step; subst step
    exact ⟨fun _ i less' => before i (by omega), nofun⟩

theorem position_min_ok {a b c : key_rs.Position} (h : core.cmp.Ord.min.trait_default key_rs.Position.Insts.CoreCmpOrd a b = ok c) :
    c.val ≤ a.val ∧ c.val ≤ b.val := by
  simp only [core.cmp.Ord.min.trait_default, core.cmp.Ord.min.default, core.cmp.Ord.min_body, bind_ok_iff] at h
  obtain ⟨less, compared, h⟩ := h
  have compared := position_compares.1 compared
  split at h <;> rename_i less <;> rw [compared] at less <;> simp only [ok.injEq] at h <;> subst h <;> simp at less <;> omega

/-- What `next` returns if the app has not ended, in the terms of the code. -/
def Continues (self : app.App) (handled : List key_rs.Position) (events : List app.Event) (read : key_rs.Position) (result : app.Next) : Prop :=
  (∃ after, result = .Read after ∧ read.val ≤ after.val ∧ (∀ position ∈ handled, after.val ≤ max read.val position.val) ∧
    ∀ event ∈ events, NoneBefore self handled event self.handlers.val.length) ∨
  ∃ index place event, result = .Call index place ∧ events[index.val]? = some event ∧ IsFirst self handled event place.val ∧
    ∀ e < index.val, ∀ event, events[e]? = some event → NoneBefore self handled event self.handlers.val.length

theorem next_cases {self : app.App} {state events : Slice app.Event} {read : key_rs.Position} {result : app.Next}
    (h : app.App.next self state events read = ok result) :
    let isCurrent := (∃ event ∈ state.val, event.position.val = self.configuration.val) ∧
      ∀ event ∈ state.val, event.handled = none → event.position.val = self.configuration.val
    let position := fun handler : app.Handler => (state.val.find? (·.key.val = handler.handled.val)).bind (·.handled)
    (result = .End ∧ (self.handlers.val = [] ∨ ¬ isCurrent ∨ ∃ handler ∈ self.handlers.val, position handler = none)) ∨
    ∃ handled : List key_rs.Position, isCurrent ∧ self.handlers.val.map position = handled.map some ∧ Continues self handled events.val read result := by
  intro isCurrent position
  simp only [app.App.next, bind_ok_iff] at h
  obtain ⟨b, empty, h⟩ := h
  split at h
  · rename_i none
    simp only [ok.injEq] at h
    refine .inl ⟨h.symm, .inl ?_⟩
    simpa [alloc.vec.Vec.is_empty, none] using empty
  rename_i some'
  simp only [bind_ok_iff] at h
  obtain ⟨b, current, h⟩ := h
  have current := is_current_ok current
  split at h
  case isFalse other => simp only [ok.injEq] at h; exact .inl ⟨h.symm, .inr (.inl fun holds => other (current.2 holds))⟩
  rename_i holds
  have current := current.1 holds
  simp only [bind_ok_iff] at h
  obtain ⟨found, called, h⟩ := h
  have positions := handled_ok called
  cases found with
  | none => simp only [ok.injEq] at h; exact .inl ⟨h.symm, .inr (.inr (positions.2 rfl))⟩
  | some handled =>
    have positions := positions.1 _ rfl
    simp only [bind_ok_iff] at h
    obtain ⟨first, there, iter, started, first', least, h⟩ := h
    refine .inr ⟨handled.val, current, positions, ?_⟩
    -- `first'` is not after the position of any handler.
    have least : ∀ position ∈ handled.val, first'.val ≤ position.val := by
      refine over_ok least (iter_vec_ok started) (fun done first => ∀ position ∈ done, first.val ≤ position.val)
        (fun first => ∀ position ∈ handled.val, first.val ≤ position.val) (by simp) (fun iter first r empty same step => ?_)
        fun iter first r done a l remaining split same step => ?_
      all_goals
        simp only [app.App.next_loop0.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
        obtain ⟨o, next, called, step⟩ := step
        have ⟨head, tail⟩ := next_ok called
      · rw [empty] at head; subst head
        simp only [List.head?_nil, ok.injEq] at step
        exact ⟨_, step.symm, same⟩
      · rw [remaining] at head tail; subst head
        simp only [List.head?_cons, bind_ok_iff, ok.injEq] at step
        obtain ⟨first'', smaller, rfl⟩ := step
        have ⟨a, b⟩ := position_min_ok smaller
        refine ⟨tail, fun position member => ?_⟩
        rcases List.mem_append.1 member with member | member
        · have := same position member; omega
        · cases List.mem_singleton.1 member; exact b
    refine loop_rule h (fun index => ∀ e < index.val, ∀ event, events.val[e]? = some event → NoneBefore self handled.val event self.handlers.val.length)
      (Continues self handled.val events.val read)
      (fun index => events.val.length - index.val) (by simp) fun index x before step => ?_
    simp only [app.App.next_loop1.body] at step
    split at step
    · rename_i less
      have less : index.val < events.val.length := by simpa using less
      simp only [bind_ok_iff] at step
      obtain ⟨event, there, found, called, step⟩ := step
      have there := slice_index_ok there
      have facts := handler_ok called
      rw [deref_ok] at facts
      cases found with
      | none =>
        simp only [bind_ok_iff, ok.injEq] at step
        obtain ⟨index', added, rfl⟩ := step
        have added := add_ok added
        rw [show (1#usize : Std.Usize).val = 1 from rfl] at added
        refine ⟨fun e less' event' h => ?_, by omega⟩
        rcases Nat.lt_or_ge e index.val with earlier | later
        · exact before e earlier event' h
        · cases show e = index.val by omega
          cases there.symm.trans h
          exact facts.1 rfl
      | some place =>
        simp only [ok.injEq] at step; subst step
        exact .inr ⟨index, place, event, rfl, there, facts.2 _ rfl, before⟩
    · rename_i less
      have less : events.val.length ≤ index.val := by simpa using less
      simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨after, most, rfl⟩ := step
      have ⟨a, b, c⟩ := position_max_ok most
      refine .inl ⟨after, rfl, a, fun position member => ?_, fun event member => ?_⟩
      · have := least position member; rcases c with rfl | rfl <;> omega
      · obtain ⟨e, bound, equal⟩ := List.mem_iff_getElem.1 member
        exact before e (by omega) event (by rw [List.getElem?_eq_getElem bound, equal])

/-! ## The loop of a host -/

/-- The current events of the state, which a host reads. -/
def stateOf (loaded : Loaded) (log : Log) : Log :=
  log.filter fun event => log.isCurrent event.1 event.2 ∧ loaded.states.any (·.isPrefixOf event.1.key)

/-- The keys of the events that a host reads. -/
def reads (loaded : Loaded) (key : Key) : Bool :=
  (loaded.states ++ loaded.app.handles.map (received loaded.name)).any (·.isPrefixOf key)

/-- `next` returns `result` for the state of a page and the events that the host has read. -/
def Returns (self : app.App) (loaded : Loaded) (state events : Log) (read : Nat) (result : app.Next) : Prop :=
  ∃ (state' events' : Slice app.Event) (read' : key_rs.Position), IsView state' (stateOf loaded state) ∧ IsView events' events ∧ read'.val = read ∧
    app.App.next self state' events' read' = ok result

/-- A host reads the events after a position when `next` returns this. -/
def Reads (pages : Protocol.Page → Prop) (self : app.App) (loaded : Loaded) : Protocol.Page → Log → Nat → Prop :=
  Protocol.Reads pages (reads loaded) fun state events read after => ∃ after', Returns self loaded state events read (.Read after') ∧ after'.val = after

theorem state_keys {self : app.App} {loaded : Loaded} (isApp : IsApp self loaded) {keys : alloc.vec.Vec key_rs.Key} (h : app.App.state self = ok keys) :
    keys.val.map (·.val) = loaded.states := by
  have := congrArg (List.flatMap fun (_, handled, failed) => [handled, failed]) isApp.handlers
  rw [state_ok h]
  simp only [List.flatMap_map] at this
  simp [Loaded.states, isApp.key, List.map_flatMap, this]

theorem prefixes_keys {self : app.App} {loaded : Loaded} (isApp : IsApp self loaded) {keys : alloc.vec.Vec key_rs.Key} (h : app.App.prefixes self = ok keys) :
    keys.val.map (·.val) = loaded.states ++ loaded.app.handles.map (received loaded.name) := by
  have := congrArg (List.flatMap fun (_, handled, failed) => [handled, failed]) isApp.handlers
  have events := congrArg (List.map (·.1)) isApp.handlers
  rw [prefixes_ok h]
  simp only [List.flatMap_map] at this
  simp only [List.map_map, Function.comp_def] at events
  simp [Loaded.states, isApp.key, List.map_flatMap, this, events, Function.comp_def]

/-- The position that the view of a state has for a type is the one of the specification. -/
theorem position_view {loaded : Loaded} {state : Log} {state' : Slice app.Event} (sorted : state.Sorted) (view : IsView state' (stateOf loaded state))
    {type : Key} (handles : type ∈ loaded.app.handles) :
    ((state'.val.find? (·.key.val = ["handled", loaded.name] ++ type)).bind (·.handled)).map (·.val) = state.handled loaded.name type := by
  have found := congrArg (List.find? fun event => event.1 = ["handled", loaded.name] ++ type) view
  rw [List.find?_map, List.find?_map] at found
  have : ((state'.val.find? (·.key.val = ["handled", loaded.name] ++ type)).bind (·.handled)).map (·.val) =
      ((stateOf loaded state).find? (·.1.key = ["handled", loaded.name] ++ type)).bind positionOf := by
    have := congrArg (Option.bind · (·.2.2)) found
    simpa [Option.bind_map, Function.comp_def, Option.map_bind] using this
  rw [this]
  have isPrefix : (loaded.states.any (·.isPrefixOf (["handled", loaded.name] ++ type))) = true := by
    refine List.any_eq_true.2 ⟨["handled", loaded.name] ++ type, List.mem_cons_of_mem _ (List.mem_flatMap.2 ⟨type, handles, by simp⟩), by simp⟩
  unfold Log.handled
  cases current : state.current (["handled", loaded.name] ++ type) with
  | none =>
    rw [List.find?_eq_none.2 fun event member => ?_]
    · rfl
    have ⟨_, h⟩ := List.mem_filter.1 member
    intro same
    simp only [decide_eq_true_eq] at same h
    have := h.1; simp only [Log.isCurrent, same, current] at this; simp at this
  | some value =>
    obtain ⟨value, place⟩ := value
    have ⟨member, _⟩ := (current_eq_some sorted).1 current
    have held : (⟨["handled", loaded.name] ++ type, some value⟩, place) ∈ stateOf loaded state :=
      List.mem_filter.2 ⟨member, by simp only [decide_eq_true_eq]; exact ⟨by simp only [Log.isCurrent, current]; simp, isPrefix⟩⟩
    cases found : (stateOf loaded state).find? (·.1.key = ["handled", loaded.name] ++ type) with
    | none => have := List.find?_eq_none.1 found _ held; simp at this
    | some event =>
      have key := List.find?_some found
      have ⟨inside, h⟩ := List.mem_filter.1 (List.mem_of_find?_eq_some found)
      simp only [decide_eq_true_eq] at key h
      have same : event.2 = place := by
        have := h.1; simp only [Log.isCurrent, key, current] at this; simpa [eq_comm] using this
      cases Protocol.unique sorted inside member same
      simp only [Option.bind_some, positionOf]
      cases value <;> simp

/-- What `next` returns if the app has not ended, in the terms of the specification. -/
theorem returns_ok {code : String → Component} {pages : Protocol.Page → Prop} {self : app.App} {loaded : Loaded} (isApp : IsApp self loaded)
    (consistent : Protocol.Consistent code pages) (from_ : loaded.From pages) {page : Protocol.Page} (known : pages page) {events : Log} {read : Nat}
    {result : app.Next} (h : Returns self loaded page.log events read result) :
    (result = .End ∧ (loaded.app.handles = [] ∨ (page.log.current ["configuration"]).map (·.2) ≠ some loaded.configuration ∨
      (∃ event ∈ page.log, page.log.isCurrent event.1 event.2 ∧ positionOf event = none ∧ event.2 ≠ loaded.configuration ∧
        loaded.states.any (·.isPrefixOf event.1.key)) ∨
      ∃ type ∈ loaded.app.handles, page.log.handled loaded.name type = none)) ∨
    (∃ after, result = .Read after ∧ loaded.Waits page.log events read after.val) ∨
    ∃ index place type event, result = .Call index place ∧ loaded.app.handles[place.val]? = some type ∧ events[index.val]? = some event ∧
      loaded.IsCurrent page.log ∧ loaded.next page.log events = some (type, event) := by
  obtain ⟨state', events', read', view, view', rfl, h⟩ := h
  have ⟨sorted, isLoaded⟩ := from_.only consistent known
  have position := fun type handles => position_view sorted view (type := type) handles
  -- The handler at an index has the keys of the type at this index.
  have handler : ∀ (i : Nat), (self.handlers.val[i]?).map (fun handler => (handler.events.val, handler.handled.val, handler.failed.val)) =
      (loaded.app.handles[i]?).map fun type => (received loaded.name type, ["handled", loaded.name] ++ type, ["failed", loaded.name] ++ type) := by
    intro i; rw [← List.getElem?_map, ← List.getElem?_map, isApp.handlers]
  have inState : ∀ event, event ∈ state'.val → ∃ event' ∈ stateOf loaded page.log, event'.1.key = event.key.val ∧ event'.2 = event.position.val ∧
      positionOf event' = event.handled.map (·.val) := by
    intro event member
    have : (event.key.val, event.position.val, event.handled.map (·.val)) ∈ (stateOf loaded page.log).map fun event => (event.1.key, event.2, positionOf event) := by
      rw [← view]; exact List.mem_map.2 ⟨event, member, rfl⟩
    obtain ⟨event', member', same⟩ := List.mem_map.1 this
    simp only [Prod.mk.injEq] at same
    exact ⟨event', member', same⟩
  have fromState : ∀ event ∈ stateOf loaded page.log, ∃ event' ∈ state'.val, event'.key.val = event.1.key ∧ event'.position.val = event.2 ∧
      event'.handled.map (·.val) = positionOf event := by
    intro event member
    have : (event.1.key, event.2, positionOf event) ∈ state'.val.map (fun event => (event.key.val, event.position.val, event.handled.map (·.val))) := by
      rw [view]; exact List.mem_map.2 ⟨event, member, rfl⟩
    obtain ⟨event', member', same⟩ := List.mem_map.1 this
    simp only [Prod.mk.injEq] at same
    exact ⟨event', member', same⟩
  have isConfiguration : (∃ event ∈ state'.val, event.position.val = self.configuration.val) ↔
      (page.log.current ["configuration"]).map (·.2) = some loaded.configuration := by
    rw [isApp.configuration]
    constructor
    · rintro ⟨event, member, same⟩
      obtain ⟨event', member', _, place, _⟩ := inState event member
      have ⟨inside, h⟩ := List.mem_filter.1 member'
      obtain ⟨c, equal, _⟩ := isLoaded event' inside (by omega)
      simp only [decide_eq_true_eq, Log.isCurrent, equal] at h
      rw [h.1, place, same]
    · intro current
      obtain ⟨⟨value, place⟩, now, rfl⟩ := Option.map_eq_some_iff.1 current
      have member := ((current_eq_some sorted).1 now).1
      obtain ⟨event, member', _, same, _⟩ := fromState (⟨["configuration"], some value⟩, loaded.configuration) (List.mem_filter.2 ⟨member, by
        simp only [decide_eq_true_eq]; exact ⟨by simp [Log.isCurrent, now], by simp [Loaded.states]⟩⟩)
      exact ⟨event, member', same⟩
  rcases next_cases h with ⟨ended, h⟩ | ⟨handled, ⟨isCurrent, noFailure⟩, positions, h⟩
  · refine .inl ⟨ended, ?_⟩
    rcases h with none | other | ⟨handler', member, none⟩
    · refine .inl ?_
      have := congrArg List.length isApp.handlers
      simpa [none, eq_comm] using this
    · by_cases current : ∃ event ∈ state'.val, event.position.val = self.configuration.val
      · refine .inr (.inr (.inl ?_))
        simp only [current, true_and, not_forall] at other
        obtain ⟨event, member, none, other⟩ := other
        obtain ⟨event', member', key, place, equal⟩ := inState event member
        have ⟨inside, h⟩ := List.mem_filter.1 member'
        simp only [decide_eq_true_eq] at h
        exact ⟨event', inside, h.1, by rw [equal, none]; rfl, by rw [place, ← isApp.configuration]; exact other, h.2⟩
      · exact .inr (.inl fun h => current (isConfiguration.2 h))
    · refine .inr (.inr (.inr ?_))
      obtain ⟨i, bound, rfl⟩ := List.mem_iff_getElem.1 member
      have same := handler i
      rw [List.getElem?_eq_getElem bound] at same
      obtain ⟨type, there, equal⟩ := Option.map_eq_some_iff.1 same.symm
      simp only [Prod.mk.injEq] at equal
      refine ⟨type, List.mem_of_getElem? there, ?_⟩
      rw [← position type (List.mem_of_getElem? there), equal.2.1]; exact congrArg (Option.map _) none
  · refine .inr ?_
    have current := isConfiguration.1 isCurrent
    have isCurrent : loaded.IsCurrent page.log := by
      refine ⟨current, fun type handles => ?_⟩
      cases failed : page.log.current (["failed", loaded.name] ++ type) with
      | none => rw [Log.value, failed]; rfl
      | some value =>
        obtain ⟨value, place⟩ := value
        have member := ((current_eq_some sorted).1 failed).1
        obtain ⟨event, member', key, same, equal⟩ := fromState (⟨["failed", loaded.name] ++ type, some value⟩, place) (List.mem_filter.2 ⟨member, by
          simp only [decide_eq_true_eq]
          exact ⟨by simp only [Log.isCurrent, failed]; simp, List.any_eq_true.2 ⟨["failed", loaded.name] ++ type,
            List.mem_cons_of_mem _ (List.mem_flatMap.2 ⟨type, handles, by simp⟩), by simp⟩⟩⟩)
        have := noFailure event member' (by simpa [positionOf] using equal)
        obtain ⟨c, equal, _⟩ := isLoaded _ member (by rw [← isApp.configuration, ← this, same])
        simp at equal
    -- The positions in the state are those of the specification.
    have handled_ : ∀ (i : Nat) type, loaded.app.handles[i]? = some type → ∃ handler' position', self.handlers.val[i]? = some handler' ∧ handled[i]? = some position' ∧
        handler'.events.val = received loaded.name type ∧ page.log.handled loaded.name type = some position'.val := by
      intro i type there
      have same := handler i
      rw [there] at same
      obtain ⟨handler', there', equal⟩ := Option.map_eq_some_iff.1 same
      simp only [Prod.mk.injEq] at equal
      have := congrArg (·[i]?) positions
      simp only [List.getElem?_map, there', Option.map_some] at this
      obtain ⟨position', found, same⟩ := Option.map_eq_some_iff.1 this.symm
      refine ⟨handler', position', there', found, equal.1, ?_⟩
      rw [← position type (List.mem_of_getElem? there), ← equal.2.1, ← same]; rfl
    have length : self.handlers.val.length = loaded.app.handles.length := by simpa using congrArg List.length isApp.handlers
    have none_ : ∀ (event : app.Event) (event' : Event × Nat), (event.key.val, event.position.val) = (event'.1.key, event'.2) → ∀ n, NoneBefore self handled event n →
        ∀ (i : Nat), i < n → ∀ type, loaded.app.handles[i]? = some type → ¬ ((received loaded.name type).isPrefixOf event'.1.key ∧
          (page.log.handled loaded.name type).any (· < event'.2) ∧ (event'.2 ∈ ([] : List Nat) → page.log.isCurrent event'.1 event'.2)) := by
      intro event event' same n none i less type there ⟨isPrefix, unhandled, _⟩
      obtain ⟨handler', position', h₁, h₂, h₃, h₄⟩ := handled_ i type there
      simp only [Prod.mk.injEq] at same
      refine none i less handler' position' h₁ h₂ ⟨?_, ?_⟩
      · rw [h₄] at unhandled; simpa [same.2] using unhandled
      · rw [h₃, same.1]; exact List.isPrefixOf_iff_prefix.1 isPrefix
    have event_ : ∀ (i : Nat), (events'.val[i]?).map (fun event => (event.key.val, event.position.val)) = (events[i]?).map fun event => (event.1.key, event.2) := by
      intro i
      have := congrArg (fun list => (list[i]?).map fun (event : Key × Nat × Option Nat) => (event.1, event.2.1)) view'
      simpa [Function.comp_def] using this
    have noneOf : ∀ (event : app.Event) (event' : Event × Nat), (event.key.val, event.position.val) = (event'.1.key, event'.2) → NoneBefore self handled event self.handlers.val.length →
        (loaded.app.handles.findSome? fun type => if (received loaded.name type).isPrefixOf event'.1.key ∧
          (page.log.handled loaded.name type).any (· < event'.2) ∧ (event'.2 ∈ ([] : List Nat) → page.log.isCurrent event'.1 event'.2)
          then some (type, event') else none) = none := by
      intro event event' same none
      refine List.findSome?_eq_none_iff.2 fun type handles => ite_eq_right ?_
      obtain ⟨i, bound, rfl⟩ := List.mem_iff_getElem.1 handles
      exact none_ event event' same _ none i (by omega) _ (List.getElem?_eq_getElem bound)
    rcases h with ⟨after, rfl, less, most, none⟩ | ⟨index, place, event, rfl, there, ⟨⟨handler', position', h₁, h₂, h₃⟩, first⟩, before⟩
    · refine .inl ⟨after, rfl, isCurrent, ?_, fun type handles => ?_, less⟩
      · refine List.findSome?_eq_none_iff.2 fun event' member => ?_
        obtain ⟨i, bound, rfl⟩ := List.mem_iff_getElem.1 member
        have same := event_ i
        rw [List.getElem?_eq_getElem bound] at same
        obtain ⟨event, there, equal⟩ := Option.map_eq_some_iff.1 same
        exact noneOf event _ equal (none event (List.mem_of_getElem? there))
      · obtain ⟨i, bound, rfl⟩ := List.mem_iff_getElem.1 handles
        obtain ⟨_, position', _, h, _, h'⟩ := handled_ i _ (List.getElem?_eq_getElem bound)
        exact ⟨_, h', most position' (List.mem_of_getElem? h)⟩
    · refine .inr ?_
      have same := event_ index.val
      rw [there] at same
      obtain ⟨event', there', equal⟩ := Option.map_eq_some_iff.1 same.symm
      have same := handler place.val
      rw [h₁] at same
      obtain ⟨type, found, equal'⟩ := Option.map_eq_some_iff.1 same.symm
      obtain ⟨_, _, h₁', h₂', _, h₄⟩ := handled_ place.val type found
      cases h₁.symm.trans h₁'; cases h₂.symm.trans h₂'
      refine ⟨index, place, type, event', rfl, found, there', isCurrent, ?_⟩
      simp only [Prod.mk.injEq] at equal equal'
      have ⟨bound, equalEvent⟩ := List.getElem?_eq_some_iff.1 there'
      have ⟨bound', equalType⟩ := List.getElem?_eq_some_iff.1 found
      refine List.findSome?_eq_some_iff.2 ⟨events.take index.val, event', events.drop (index.val + 1), ?_, ?_, fun other member => ?_⟩
      · rw [← equalEvent, List.getElem_cons_drop, List.take_append_drop]
      · refine List.findSome?_eq_some_iff.2 ⟨loaded.app.handles.take place.val, type, loaded.app.handles.drop (place.val + 1), ?_, ?_, fun other member => ?_⟩
        · rw [← equalType, List.getElem_cons_drop, List.take_append_drop]
        · refine ite_eq_left ⟨?_, ?_, nofun⟩
          · rw [equal'.1, equal.1]; exact List.isPrefixOf_iff_prefix.2 h₃.2
          · rw [h₄, equal.2]; simpa using h₃.1
        · refine ite_eq_right ?_
          obtain ⟨i, bound, rfl⟩ := List.mem_iff_getElem.1 member
          simp only [List.length_take] at bound
          exact none_ event event' (by simp [equal]) _ first i (by omega) _ (by rw [List.getElem_take, List.getElem?_eq_getElem])
      · obtain ⟨i, bound, rfl⟩ := List.mem_iff_getElem.1 member
        simp only [List.length_take] at bound
        have same := event_ i
        rw [show events[i]? = some events[i] from List.getElem?_eq_getElem (by omega)] at same
        obtain ⟨event, there, equal⟩ := Option.map_eq_some_iff.1 same
        rw [List.getElem_take]
        exact noneOf event _ equal (before i (by omega) event there)

variable {code : String → Component} {pages : Protocol.Page → Prop} {self : app.App} {loaded : Loaded} {state : Protocol.Page} {events : Log} {read : Nat}

theorem waits_ok (isApp : IsApp self loaded) (consistent : Protocol.Consistent code pages) (from_ : loaded.From pages) (page : Protocol.Page)
    (events : Log) (read after : Nat) (known : pages page) (h : ∃ after', Returns self loaded page.log events read (.Read after') ∧ after'.val = after) :
    loaded.Waits page.log events read after := by
  obtain ⟨after', h, rfl⟩ := h
  rcases returns_ok isApp consistent from_ known h with ⟨h, _⟩ | ⟨after, h, waits⟩ | ⟨_, _, _, _, h, _⟩ <;> cases h
  exact waits

theorem reads_received {type : Key} (handles : type ∈ loaded.app.handles) (key : Key) (isPrefix : received loaded.name type <+: key) :
    reads loaded key := by
  refine List.any_eq_true.2 ⟨received loaded.name type, List.mem_append_right _ (List.mem_map.2 ⟨type, handles, rfl⟩), List.isPrefixOf_iff_prefix.2 isPrefix⟩

/-- `Read` is returned when the app has handled every event that it receives, up to the position that the host has read. -/
theorem next_read (isApp : IsApp self loaded) (consistent : Protocol.Consistent code pages) (from_ : loaded.From pages)
    (h : Reads pages self loaded state events read) {after : key_rs.Position} (result : Returns self loaded state.log events read (.Read after)) :
    read ≤ after.val ∧ ((events = [] ∧ read = 0) ∨ ∃ page, Protocol.Received pages page ∧ page.position = read ∧
      state.log.next page.log loaded.name loaded.app page.expired = none) := by
  have waits := waits_ok isApp consistent from_
  have ⟨known, _⟩ := h.seen consistent waits fun _ => reads_received
  have ⟨isCurrent, ended, _, less⟩ := waits state events read after.val known ⟨after, result, rfl⟩
  refine ⟨less, (h.next consistent waits (fun _ => reads_received) isCurrent).imp_right fun ⟨page, received_, same, equal⟩ => ⟨page, received_, same, ?_⟩⟩
  rw [equal, ended]

/-- The indices of `Call` are those of an event that the host has read and of a type that the app handles. -/
theorem call_index (isApp : IsApp self loaded) {index place : Std.Usize} (result : Returns self loaded state.log events read (.Call index place)) :
    ∃ type event position, loaded.app.handles[place.val]? = some type ∧ events[index.val]? = some (event, position) := by
  obtain ⟨state', events', read', _, view, _, h⟩ := result
  rcases next_cases h with ⟨h, _⟩ | ⟨handled, _, _, ⟨_, h, _⟩ | ⟨index', place', event, same, there, ⟨⟨handler, _, found, _⟩, _⟩, _⟩⟩
  · cases h
  · cases h
  cases same
  have handles := congrArg (·[place.val]?) isApp.handlers
  have view := congrArg (·[index.val]?) view
  simp only [List.getElem?_map, there, found, Option.map_some] at handles view
  obtain ⟨type, handles, _⟩ := Option.map_eq_some_iff.1 handles.symm
  obtain ⟨⟨event, position⟩, view, _⟩ := Option.map_eq_some_iff.1 view.symm
  exact ⟨type, event, position, handles, view⟩

/-- A host that calls the component as `next` says, and appends what the documentation says, performs the transaction `call` with
the first event that the app has not handled. `expired` are the positions that the pages do not have. -/
theorem next_call (isApp : IsApp self loaded) (from_ : loaded.From pages) (h : Reads pages self loaded state events read) {index place : Std.Usize}
    (result : Returns self loaded state.log events read (.Call index place)) :
    ∃ type event position expired, loaded.app.handles[place.val]? = some type ∧ events[index.val]? = some (event, position) ∧
      ∀ (batch : Protocol.Batch) (value : Key → Option Value), batch.transaction = .call loaded.name none expired →
        loaded.Calls code pages state type event position batch value → batch.FromApp code pages := by
  by_cases consistent : Protocol.Consistent code pages
  · have waits := waits_ok isApp consistent from_
    have ⟨known, _⟩ := h.seen consistent waits fun _ => reads_received
    rcases returns_ok isApp consistent from_ known result with ⟨h, _⟩ | ⟨after, h, _⟩ | ⟨index', place', type, ⟨event, position⟩, same, handles, there, isCurrent, first⟩
    · cases h
    · cases h
    cases same
    obtain ⟨next, _, _, computed⟩ := h.computed consistent waits (fun _ => reads_received) isCurrent from_ first
    exact ⟨type, event, position, next.expired, handles, there, fun batch value transaction calls _ => ⟨state, next, value, computed batch value transaction calls⟩⟩
  · obtain ⟨type, event, position, handles, there⟩ := call_index isApp result
    refine ⟨type, event, position, [], handles, there, fun batch value _ calls sent => ?_⟩
    rcases sent with empty | holds
    · rw [calls.events] at empty; unfold Loaded.publishes at empty; split at empty <;> simp at empty
    · exact absurd holds consistent

/-- The pages that hosts have received are consistent, so `batch.FromApp` makes a batch one that the step `compute` permits. -/
theorem pages_consistent {V : Type} {value : V → Value} {clone : core.clone.Clone V} (clones : Clones clone) {t : State V}
    (reachable : Reachable value code clone t) : Protocol.Consistent code (· ∈ t.pages) := by
  obtain ⟨s, layout, reachable, sim⟩ := simulates clones reachable
  rw [sim.pages]; exact Protocol.consistent reachable

/-- An app ends only if it handles nothing, if another configuration is current, or if a call has failed. -/
theorem next_end (isApp : IsApp self loaded) (consistent : Protocol.Consistent code pages) (from_ : loaded.From pages)
    (known : pages state) (isCurrent : state.isCurrent) (result : Returns self loaded state.log events read .End) :
    loaded.app.handles = [] ∨ (state.log.current ["configuration"]).map (·.2) ≠ some loaded.configuration ∨
      ∃ event ∈ state.log, state.log.isCurrent event.1 event.2 ∧ ["failed", loaded.name] <+: event.1.key := by
  have ⟨sorted_, isLoaded⟩ := from_.only consistent known
  obtain ⟨history, durable, valid, _, shows⟩ := consistent
  have inside : ∀ event ∈ state.log, event ∈ history.log := fun event member => by
    rw [(shows _ known).1] at member; exact (Protocol.mem_upto.1 (List.mem_filter.1 member).1).1
  rcases returns_ok isApp ⟨history, durable, valid, ‹_›, shows⟩ from_ known result with ⟨_, h⟩ | ⟨after, h, _⟩ | ⟨_, _, _, _, h, _⟩
  · rcases h with h | h | ⟨event, member, current, none, other, isPrefix⟩ | ⟨type, handles, none⟩
    · exact .inl h
    · exact .inr (.inl h)
    · have ⟨configuration, handled⟩ := Protocol.state_values valid event (inside event member)
      obtain ⟨key, listed, isPrefix⟩ := List.any_eq_true.1 isPrefix
      have isPrefix := List.isPrefixOf_iff_prefix.1 isPrefix
      simp only [Loaded.states, List.mem_cons, List.mem_flatMap, List.not_mem_nil, or_false] at listed
      rcases listed with rfl | ⟨type, handles, rfl | rfl⟩
      · obtain ⟨rest, same⟩ := isPrefix
        have key := configuration (by rw [← same]; rfl)
        refine .inr (.inl fun h => other ?_)
        simp only [Log.isCurrent, key, h, decide_eq_true_eq, Option.some.injEq] at current
        exact current.symm
      · obtain ⟨rest, same⟩ := isPrefix
        have head : event.1.key.head? = some "handled" := by rw [← same]; rfl
        obtain ⟨value, _⟩ := (Protocol.isCurrent_iff sorted_ member).1 current
        obtain ⟨value, equal⟩ := Option.ne_none_iff_exists'.1 value
        rcases handled head value equal with rfl | ⟨position, rfl⟩ <;> simp [positionOf, head, equal] at none
      · exact .inr (.inr ⟨event, member, current, (List.prefix_append ..).trans isPrefix⟩)
    · refine .inr (.inl fun h => ?_)
      obtain ⟨before, rest, rfl, _, equal⟩ := Protocol.shows_split valid (shows _ known) isCurrent
      have valid' := valid_prefix valid
      obtain ⟨⟨value, place⟩, now, rfl⟩ := Option.map_eq_some_iff.1 h
      obtain ⟨c, same, found⟩ := isLoaded _ ((current_eq_some sorted_).1 now).1 rfl
      cases same
      have := Protocol.begun valid' loaded.name loaded.app (by unfold Log.configuration Log.value; rw [← equal, now]; exact found) type handles
      obtain ⟨value, some_⟩ := Option.isSome_iff_exists.1 this
      obtain ⟨⟨value, place⟩, current, rfl⟩ := Option.map_eq_some_iff.1 some_
      have member := ((current_eq_some (sorted valid')).1 current).1
      unfold Log.handled at none
      rw [equal, current] at none
      rcases (Protocol.state_values valid' _ member).2 rfl _ rfl with rfl | ⟨position, rfl⟩ <;> simp at none
  · cases h
  · cases h

end Locket.Code
