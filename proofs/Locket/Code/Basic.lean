import Locket.Code.Funs

/-!
# Calls that return

Every statement on the code is about a call that returns: `f x = ok r → …`. A panic ends the process.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket

theorem bind_ok_iff {α : Type u} {β : Type v} {x : Result α} {f : α → Result β} {r : β} :
    Std.bind x f = ok r ↔ ∃ a, x = ok a ∧ f a = ok r := by
  cases x with
  | ret a => simp
  | vis i k => simp
  | div => simp

/-- What a call has returned step by step. -/
macro "returns" h:ident : tactic => `(tactic| simp only [bind_ok_iff, bind_tc_eq, pure_tc_eq, Prod.exists, uncurry_apply_pair,
  Result.ok.injEq, Prod.mk.injEq, lift] at $h:ident)

theorem loop_ok {α β : Type} {body : α → Result (ControlFlow α β)} {x : α} {r : β} :
    loop body x = ok r ↔ ∃ next, body x = ok next ∧
      match next with | .cont y => loop body y = ok r | .done r' => r' = r := by
  rw [loop.eq_def]
  rw [bind_ok_iff]
  refine exists_congr fun next => and_congr_right fun _ => ?_
  cases next <;> simp

/-- The rule for loops: `P` holds before each round, and `Q` of the result. -/
theorem loop_rule {S β : Type} {body : S → Result (ControlFlow S β)} {s : S} {r : β} (h : loop body s = ok r)
    (P : S → Prop) (Q : β → Prop) (measure : S → Nat) (start : P s)
    (round : ∀ s x, P s → body s = ok x → match x with | .cont s' => P s' ∧ measure s' < measure s | .done r => Q r) : Q r := by
  generalize equal : measure s = n
  induction n using Nat.strongRecOn generalizing s with
  | ind n ih =>
    obtain ⟨x, step, h⟩ := loop_ok.1 h
    have := round s x start step
    cases x with
    | cont s' => exact ih _ (equal ▸ this.2) h this.1 rfl
    | done r' => cases h; exact this

/-! ## Numbers -/

theorem add_ok {ty : UScalarTy} {a b c : UScalar ty} (h : a + b = ok c) : c.val = a.val + b.val := by
  have := UScalar.add_equiv a b
  rw [h] at this
  simpa using this.2.1

theorem sub_ok {ty : UScalarTy} {a b c : UScalar ty} (h : a - b = ok c) : b.val ≤ a.val ∧ c.val = a.val - b.val := by
  have := UScalar.sub_equiv a b
  rw [h] at this
  have := this.2.1
  omega

theorem mul_ok {ty : UScalarTy} {a b c : UScalar ty} (h : a * b = ok c) : c.val = a.val * b.val := by
  have := UScalar.mul_equiv a b
  rw [show a.mul b = ok c from h] at this
  exact this.2.1

theorem next_position_ok {a b : key_rs.Position} (h : key_rs.Position.next a = ok b) : b.val = a.val + 1 := by
  simp only [key_rs.Position.next, bind_ok_iff, ok.injEq] at h
  obtain ⟨c, added, rfl⟩ := h
  simpa using add_ok added

/-! ## Iterators of slices -/

/-- What an iterator of a slice has not returned. -/
def rest {T : Type} (iter : core.slice.iter.Iter T) : List T := iter.slice.val.drop iter.i

theorem next_ok {T : Type} {iter iter' : core.slice.iter.Iter T} {a : Option T}
    (h : core.slice.iter.IteratorSliceIter.next iter = ok (a, iter')) : a = (rest iter).head? ∧ rest iter' = (rest iter).tail := by
  unfold core.slice.iter.IteratorSliceIter.next at h
  split at h
  · rename_i less
    simp only [ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    have less : iter.i < iter.slice.val.length := by simpa using less
    simp [rest, List.head?_drop, less]; rfl
  · rename_i less
    simp only [ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    have less : iter.slice.val.length ≤ iter.i := by simpa using less
    simp [rest, List.drop_eq_nil_of_le less]

theorem next_owned_ok {T : Type} {iter iter' : alloc.vec.into_iter.IntoIter T} {a : Option T}
    (h : alloc.vec.into_iter.IteratorIntoIter.next iter = ok (a, iter')) :
    a = (alloc.vec.Vec.val iter).head? ∧ alloc.vec.Vec.val iter' = (alloc.vec.Vec.val iter).tail := by
  unfold alloc.vec.into_iter.IteratorIntoIter.next at h
  split at h <;> rename_i equal <;> simp only [ok.injEq, Prod.mk.injEq] at h <;> obtain ⟨rfl, rfl⟩ := h <;> simp [equal]

/-! ## Copies -/

/-- Whether `clone` returns the value. The caller's type of values is assumed to have such an instance. -/
def Clones {T : Type} (inst : core.clone.Clone T) : Prop := ∀ a b, inst.clone a = ok b → b = a

theorem mapM_clones {T : Type} {f : T → Result T} (clones : ∀ a b, f a = ok b → b = a) :
    ∀ {l l' : List T}, l.mapM f = ok l' → l' = l := by
  intro l
  induction l with
  | nil => intro l' h; simpa [pure] using h.symm
  | cons a l ih =>
    intro l' h
    simp only [List.mapM_cons, bind_tc_eq, bind_ok_iff] at h
    obtain ⟨b, hb, bs, hbs, h⟩ := h
    simp only [pure, ok.injEq] at h
    rw [← h, clones _ _ hb, ih hbs]

/-! ## Maps and sets -/

/-- Whether an instance compares by a strict order. -/
structure Orders {K : Type} (inst : core.cmp.Ord K) (lt : K → K → Prop) : Prop where
  irrefl : ∀ a, ¬ lt a a
  trans : ∀ a b c, lt a b → lt b c → lt a c
  ofGt : ∀ a b, inst.cmp a b = ok .gt → lt b a
  ofEq : ∀ a b, inst.cmp a b = ok .eq → a = b
  ofLt : ∀ a b, inst.cmp a b = ok .lt → lt a b

section
variable {K V : Type} {inst : core.cmp.Ord K} {lt : K → K → Prop} (orders : Orders inst lt)
include orders

theorem Orders.ne {a b : K} (h : lt a b) : a ≠ b := fun equal => orders.irrefl b (equal ▸ h)

/-- Entries in ascending order, each with another key. -/
abbrev Ascending (lt : K → K → Prop) (entries : List (K × V)) : Prop := entries.Pairwise (lt ·.1 ·.1)

theorem insertEntry_ok {k : K} {v : V} : ∀ {entries old entries'}, insertEntry inst.cmp k v entries = ok (old, entries') →
    Ascending lt entries → Ascending lt entries' ∧ (∀ e, e ∈ entries' ↔ e = (k, v) ∨ e ∈ entries ∧ e.1 ≠ k) ∧
      ∀ v', old = some v' ↔ (k, v') ∈ entries := by
  intro entries
  induction entries with
  | nil =>
    intro old entries' h _
    simp only [insertEntry, ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    simp
  | cons e entries ih =>
    obtain ⟨k', v'⟩ := e
    intro old entries' h ascending
    have ⟨before, rest⟩ := List.pairwise_cons.1 ascending
    simp only [insertEntry, bind_ok_iff] at h
    obtain ⟨order, compared, h⟩ := h
    cases order with
    | lt =>
      simp only [ok.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      have less := orders.ofLt _ _ compared
      have all : ∀ e ∈ (k', v') :: entries, lt k e.1 := by
        intro e member
        rcases List.mem_cons.1 member with rfl | member
        · exact less
        · exact orders.trans _ _ _ less (before e member)
      refine ⟨List.pairwise_cons.2 ⟨all, ascending⟩, fun e => ?_, fun v'' => ⟨nofun, fun member => absurd (all _ member) (orders.irrefl _)⟩⟩
      rw [List.mem_cons]
      exact or_congr_right ⟨fun member => ⟨member, fun equal => orders.irrefl k (equal ▸ all e member)⟩, (·.1)⟩
    | eq =>
      cases orders.ofEq _ _ compared
      simp only [ok.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      refine ⟨List.pairwise_cons.2 ⟨before, rest⟩, fun e => ?_, fun v'' => ?_⟩
      · rw [List.mem_cons, List.mem_cons]
        refine or_congr_right ⟨fun member => ⟨.inr member, fun equal => orders.irrefl k ?_⟩, fun ⟨member, other⟩ =>
          member.resolve_left fun equal => other (by rw [equal])⟩
        have := before e member; rwa [equal] at this
      · rw [List.mem_cons, Prod.mk.injEq, Option.some.injEq]
        exact ⟨fun h => .inl ⟨rfl, h.symm⟩, fun h => (h.resolve_right fun member => orders.irrefl k (before (k, _) member)).2.symm⟩
    | gt =>
      simp only [bind_ok_iff] at h
      obtain ⟨⟨old', entries''⟩, inserted, h⟩ := h
      simp only [uncurry_apply_pair, ok.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      have less := orders.ofGt _ _ compared
      have ⟨ascending', member', old⟩ := ih inserted rest
      refine ⟨List.pairwise_cons.2 ⟨fun e member => ?_, ascending'⟩, fun e => ?_, fun v'' => ?_⟩
      · rcases (member' e).1 member with rfl | ⟨member, _⟩
        · exact less
        · exact before e member
      · rw [List.mem_cons, member', List.mem_cons]
        constructor
        · rintro (rfl | rfl | ⟨member, other⟩)
          · exact .inr ⟨.inl rfl, orders.ne less⟩
          · exact .inl rfl
          · exact .inr ⟨.inr member, other⟩
        · rintro (rfl | ⟨rfl | member, other⟩)
          · exact .inr (.inl rfl)
          · exact .inl rfl
          · exact .inr (.inr ⟨member, other⟩)
      · rw [old, List.mem_cons, Prod.mk.injEq]
        exact ⟨.inr, fun h => h.resolve_left fun h => orders.ne less h.1.symm⟩

theorem findEntry_ok {k : K} : ∀ {entries : List (K × V)} {found}, findEntry (inst.cmp k) entries = ok found →
    Ascending lt entries → ∀ v, found = some v ↔ (k, v) ∈ entries := by
  intro entries
  induction entries with
  | nil => intro found h _ v; simp only [findEntry, ok.injEq] at h; subst h; simp
  | cons e entries ih =>
    obtain ⟨k', v'⟩ := e
    intro found h ascending v
    have ⟨before, rest⟩ := List.pairwise_cons.1 ascending
    simp only [findEntry, bind_ok_iff] at h
    obtain ⟨order, compared, h⟩ := h
    have other (different : k ≠ k') (h : findEntry (inst.cmp k) entries = ok found) :
        found = some v ↔ (k, v) ∈ (k', v') :: entries := by
      rw [ih h rest v, List.mem_cons, Prod.mk.injEq]
      exact ⟨.inr, fun h => h.resolve_left fun h => different h.1⟩
    cases order with
    | lt => exact other (orders.ne (orders.ofLt _ _ compared)) h
    | gt => exact other (orders.ne (orders.ofGt _ _ compared)).symm h
    | eq =>
      cases orders.ofEq _ _ compared
      simp only [ok.injEq] at h
      subst h
      rw [List.mem_cons, Prod.mk.injEq, Option.some.injEq]
      exact ⟨fun h => .inl ⟨rfl, h.symm⟩, fun h => (h.resolve_right fun member => orders.irrefl k (before (k, _) member)).2.symm⟩

theorem removeEntry_ok {k : K} : ∀ {entries : List (K × V)} {old entries'}, removeEntry (inst.cmp k) entries = ok (old, entries') →
    Ascending lt entries → entries'.Sublist entries ∧ ∀ e, e ∈ entries' ↔ e ∈ entries ∧ e.1 ≠ k := by
  intro entries
  induction entries with
  | nil =>
    intro old entries' h _
    simp only [removeEntry, ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    simp
  | cons e entries ih =>
    obtain ⟨k', v'⟩ := e
    intro old entries' h ascending
    have ⟨before, rest⟩ := List.pairwise_cons.1 ascending
    simp only [removeEntry, bind_ok_iff] at h
    obtain ⟨order, compared, h⟩ := h
    have other (different : k ≠ k') {old'} (h : removeEntry (inst.cmp k) entries = ok old') :
        ((k', v') :: old'.2).Sublist ((k', v') :: entries) ∧
          ∀ e, e ∈ (k', v') :: old'.2 ↔ e ∈ (k', v') :: entries ∧ e.1 ≠ k := by
      have ⟨sub, member⟩ := ih h rest
      refine ⟨sub.cons_cons _, fun e => ?_⟩
      rw [List.mem_cons, member, List.mem_cons]
      constructor
      · rintro (rfl | ⟨member, other⟩)
        · exact ⟨.inl rfl, different.symm⟩
        · exact ⟨.inr member, other⟩
      · rintro ⟨rfl | member, other⟩
        · exact .inl rfl
        · exact .inr ⟨member, other⟩
    cases order with
    | eq =>
      cases orders.ofEq _ _ compared
      simp only [ok.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      refine ⟨List.sublist_cons_self _ _, fun e => ?_⟩
      rw [List.mem_cons]
      refine ⟨fun member => ⟨.inr member, fun equal => orders.irrefl k ?_⟩, fun ⟨member, other⟩ =>
        member.resolve_left fun equal => other (by rw [equal])⟩
      have := before e member; rwa [equal] at this
    | lt | gt =>
      simp only [bind_ok_iff] at h
      obtain ⟨⟨old', entries''⟩, removed, h⟩ := h
      simp only [uncurry_apply_pair, ok.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      first
        | exact other (orders.ne (orders.ofLt _ _ compared)) removed
        | exact other (orders.ne (orders.ofGt _ _ compared)).symm removed
end

/-! ## The order of positions and keys -/

theorem position_eq_ok {a b : key_rs.Position} {result : Bool} (h : key_rs.Position.Insts.CoreCmpPartialEqPosition.eq a b = ok result) :
    result = decide (a.val = b.val) := by
  simp only [key_rs.Position.Insts.CoreCmpPartialEqPosition.eq, ok.injEq] at h
  subst h
  simp [UScalar.eq_equiv]

/-- The comparisons of positions are those of their numbers. -/
theorem position_compares {a b : key_rs.Position} {result : Bool} :
    (core.cmp.PartialOrd.lt.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition a b = ok result → result = decide (a.val < b.val)) ∧
    (core.cmp.PartialOrd.le.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition a b = ok result → result = decide (a.val ≤ b.val)) ∧
    (core.cmp.PartialOrd.gt.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition a b = ok result → result = decide (b.val < a.val)) ∧
    (core.cmp.PartialOrd.ge.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition a b = ok result → result = decide (b.val ≤ a.val)) := by
  refine ⟨fun h => ?_, fun h => ?_, fun h => ?_, fun h => ?_⟩ <;>
    simp only [core.cmp.PartialOrd.lt.trait_default, core.cmp.PartialOrd.lt.default, core.cmp.PartialOrd.lt_body,
      core.cmp.PartialOrd.le.trait_default, core.cmp.PartialOrd.le.default, core.cmp.PartialOrd.le_body,
      core.cmp.PartialOrd.gt.trait_default, core.cmp.PartialOrd.gt.default, core.cmp.PartialOrd.gt_body,
      core.cmp.PartialOrd.ge.trait_default, core.cmp.PartialOrd.ge.default, core.cmp.PartialOrd.ge_body,
      key_rs.Position.Insts.CoreCmpPartialOrdPosition.partial_cmp, key_rs.Position.Insts.CoreCmpOrd.cmp, core.cmp.impls.OrdU64.cmp,
      bind_tc_eq, bind_ok_iff, ok.injEq, exists_eq_left', Option.some.injEq] at h <;>
    subst h <;> rw [decide_eq_decide] <;> simp only [Nat.compare_eq_lt, Nat.compare_eq_gt, Nat.compare_eq_eq] <;> omega

theorem deref_ok {T : Type} (v : alloc.vec.Vec T) : (alloc.vec.Vec.deref v).val = v.val := by
  simp [alloc.vec.Vec.deref]

theorem position_orders : Orders key_rs.Position.Insts.CoreCmpOrd (fun a b => a.val < b.val) := by
  refine ⟨fun a => Nat.lt_irrefl _, fun _ _ _ => Nat.lt_trans, fun a b h => ?_, fun a b h => ?_, fun a b h => ?_⟩ <;>
    simp only [key_rs.Position.Insts.CoreCmpOrd.cmp, ok.injEq, core.cmp.impls.OrdU64.cmp] at h
  · exact Nat.compare_eq_gt.1 h
  · exact UScalar.eq_of_val_eq (Nat.compare_eq_eq.1 h)
  · exact Nat.compare_eq_lt.1 h

theorem string_compare {a b : String} :
    (compare a b = .lt → a < b) ∧ (compare a b = .eq → a = b) ∧ (compare a b = .gt → b < a) := by
  exact ⟨Std.compare_eq_lt.1, Std.LawfulEqOrd.eq_of_compare, Std.compare_eq_gt.1⟩

theorem compareLists_ok : ∀ {a b : List String} {order}, compareLists alloc.string.String.Insts.CoreCmpOrd.cmp a b = ok order →
    (order = .lt → a < b) ∧ (order = .eq → a = b) ∧ (order = .gt → b < a) := by
  intro a
  induction a with
  | nil =>
    intro b order h
    cases b <;> simp only [compareLists, ok.injEq] at h <;> subst h <;> simp
  | cons a l ih =>
    intro b order h
    cases b with
    | nil => simp only [compareLists, ok.injEq] at h; subst h; simp
    | cons b l' =>
      simp only [compareLists, alloc.string.String.Insts.CoreCmpOrd.cmp, bind_ok_iff, ok.injEq, exists_eq_left'] at h
      split at h
      · rename_i equal
        have equal : a = b := string_compare.2.1 equal
        subst equal
        have ⟨lt, eq, gt⟩ := ih h
        simp only [List.cons_lt_cons_iff, List.cons.injEq, true_and]
        exact ⟨fun h => .inr (lt h), eq, fun h => .inr (gt h)⟩
      · rename_i other
        simp only [ok.injEq] at h
        subst h
        simp only [List.cons_lt_cons_iff, List.cons.injEq]
        exact ⟨fun h => .inl (string_compare.1 h), fun h => absurd h other, fun h => .inl (string_compare.2.2 h)⟩

theorem key_orders : Orders key_rs.Key.Insts.CoreCmpOrd (fun a b => a.val < b.val) := by
  refine ⟨fun a => List.lt_irrefl _, fun _ _ _ => List.lt_trans, fun a b h => ?_, fun a b h => ?_, fun a b h => ?_⟩
  · exact (compareLists_ok h).2.2 rfl
  · exact alloc.vec.Vec.ext _ _ ((compareLists_ok h).2.1 rfl)
  · exact (compareLists_ok h).1 rfl

/-- The order of references to keys is that of the keys. -/
theorem key_ref_orders : Orders (Shared0A.Insts.CoreCmpOrd key_rs.Key.Insts.CoreCmpOrd) (fun a b => a.val < b.val) :=
  ⟨key_orders.irrefl, key_orders.trans, key_orders.ofGt, key_orders.ofEq, key_orders.ofLt⟩

theorem prefix_le {p k : List String} (h : p <+: k) : ¬ k < p := by
  obtain ⟨rest, rfl⟩ := h
  induction p with
  | nil => simp
  | cons a p ih => simp only [List.cons_append, List.cons_lt_cons_iff, not_or]; exact ⟨Std.lt_irrefl, fun h => ih h.2⟩

/-- The keys below a prefix follow it without a gap. -/
theorem prefix_between {p a b : List String} (after : ¬ a < p) (less : a < b) (h : p <+: b) : p <+: a := by
  induction p generalizing a b with
  | nil => exact List.nil_prefix
  | cons x p ih =>
    obtain ⟨rest, rfl⟩ := h
    cases a with
    | nil => simp at after
    | cons y a =>
      simp only [List.cons_append, List.cons_lt_cons_iff, not_or, not_and] at after less
      have equal : y = x := by
        rcases less with less | less
        · exact absurd less after.1
        · exact less.1
      subst equal
      have less := less.resolve_left (Std.lt_irrefl)
      exact List.cons_prefix_cons.2 ⟨rfl, ih (after.2 rfl) less.2 (List.prefix_append ..)⟩

theorem key_ext {a b : key_rs.Key} (h : a.val = b.val) : a = b := alloc.vec.Vec.ext _ _ h

/-! ## Vectors and slices -/

theorem vec_clone_ok {T : Type} {inst : core.clone.Clone T} (clones : Clones inst) {v v' : alloc.vec.Vec T}
    (h : alloc.vec.CloneVec.clone inst v = ok v') : v' = v := by
  have all : ∀ {l : List T} {l'}, List.mapM_with_length inst.clone l = ok l' → l'.val = l := by
    intro l
    induction l with
    | nil => intro l' h; simp only [List.mapM_with_length, pure_tc_eq, ok.injEq] at h; subst h; rfl
    | cons a l ih =>
      intro l' h
      simp only [List.mapM_with_length, bind_tc_eq, pure_tc_eq, bind_ok_iff, ok.injEq] at h
      obtain ⟨rest, others, b, cloned, h⟩ := h
      subst h
      simp [clones _ _ cloned, ih others]
  simp only [alloc.vec.CloneVec.clone, Slice.clone, List.clone, bind_tc_eq, bind_ok_iff, ok.injEq] at h
  obtain ⟨s, ⟨l, copied, h'⟩, h⟩ := h
  subst h h'
  refine alloc.vec.Vec.ext _ _ ?_
  simp [alloc.vec.Vec.val, all copied]

theorem push_ok {T : Type} {v v' : alloc.vec.Vec T} {a : T} (h : v.push a = ok v') : v'.val = v.val ++ [a] := by
  unfold alloc.vec.Vec.push at h
  simp only at h
  split at h
  · simp only [ok.injEq] at h; subst h; simp
  · simp at h

theorem index_ok {T : Type} {v : alloc.vec.Vec T} {i : Std.Usize} {a : T}
    (h : alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice T) v i = ok a) : v.val[i.val]? = some a := by
  simp only [alloc.vec.Vec.index, core.slice.index.Usize.index, Slice.index_usize] at h
  split at h
  · simp at h
  · rename_i equal
    simp only [ok.injEq] at h
    subst h
    exact equal

/-- `partition_point` for a slice in which the elements that fulfil the condition are those before the others. -/
theorem partition_point_ok {T P : Type} {inst : core.ops.function.FnMut P T Bool} {s : Slice T} {p : P} {i : Std.Usize}
    (h : core.slice.Slice.partition_point inst s p = ok i) (f : T → Bool) (calls : ∀ a r, inst.call_mut p a = ok r → r.1 = f a)
    (partitioned : s.val.Pairwise fun a b => f b → f a) : i.val = (s.val.takeWhile f).length := by
  have results : ∀ {l : List T} {r}, (l.mapM fun a => Std.bind (inst.call_mut p a) (uncurry fun result _ => ok result)) = ok r →
      r = l.map f := by
    intro l
    induction l with
    | nil => intro r h; simpa [pure_tc_eq] using h.symm
    | cons a l ih =>
      intro r h
      simp only [List.mapM_cons, bind_tc_eq, pure_tc_eq, bind_ok_iff, ok.injEq, Prod.exists, uncurry_apply_pair] at h
      obtain ⟨b, ⟨b', p', called, rfl⟩, bs, others, rfl⟩ := h
      have := calls _ _ called
      simp only at this
      rw [List.map_cons, this, ih others]
  have split_ : ∀ {l : List T}, (l.Pairwise fun a b => f b → f a) →
      l.map f = (l.map f).takeWhile id ++ List.replicate (l.length - ((l.map f).takeWhile id).length) false := by
    intro l partitioned
    induction l with
    | nil => rfl
    | cons a l ih =>
      have ⟨before, rest⟩ := List.pairwise_cons.1 partitioned
      cases holds : f a with
      | true => simpa [holds] using ih rest
      | false =>
        have none : l.map f = List.replicate l.length false := by
          refine List.eq_replicate_iff.2 ⟨by simp, fun b member => ?_⟩
          obtain ⟨c, inside, rfl⟩ := List.mem_map.1 member
          cases holds' : f c with
          | false => rfl
          | true => rw [before c inside holds'] at holds; cases holds
        simp [holds, List.replicate_succ, none]
  simp only [core.slice.Slice.partition_point, bind_ok_iff] at h
  obtain ⟨r, called, h⟩ := h
  cases results called
  split at h
  · rename_i other; exact absurd (by simpa using split_ partitioned) other
  · split at h
    · simp only [ok.injEq] at h; subst h; simp [List.takeWhile_map]
    · simp at h

theorem starts_with_ok {key p : key_rs.Key} {result : Bool} (h : key_rs.Key.starts_with key p = ok result) :
    result = true ↔ p.val <+: key.val := by
  have go : ∀ n (i : Std.Usize), n = p.val.length - i.val → p.val.length ≤ key.val.length → p.val.take i.val = key.val.take i.val →
      key_rs.Key.starts_with_loop key p i = ok result → (result = true ↔ p.val <+: key.val) := by
    intro n
    induction n using Nat.strongRecOn with
    | ind n ih =>
      intro i measure long same h
      unfold key_rs.Key.starts_with_loop at h
      rw [loop_ok] at h
      obtain ⟨next, step, h⟩ := h
      simp only [key_rs.Key.starts_with_loop.body] at step
      split at step
      · rename_i less
        have less : i.val < p.val.length := by simpa using less
        simp only [bind_ok_iff, core.cmp.PartialEq.ne.trait_default, core.cmp.PartialEq.ne.default, bind_tc_eq,
          alloc.string.String.Insts.CoreCmpPartialEqString.eq, ok.injEq, exists_eq_left'] at step
        obtain ⟨a, ha, b, hb, step⟩ := step
        have ha := index_ok ha
        have hb := index_ok hb
        split at step
        · rename_i holds
          simp only [ok.injEq] at step
          subst step h
          have different : a ≠ b := by simpa using holds
          refine ⟨nofun, fun ⟨rest, equal⟩ => absurd ?_ different⟩
          rw [← equal, List.getElem?_append_left less, ha] at hb
          exact Option.some.inj hb
        · rename_i holds
          have equal : a = b := by simpa using holds
          simp only [bind_ok_iff, ok.injEq] at step
          obtain ⟨i', added, step⟩ := step
          subst step equal
          have added := add_ok added
          have added : i'.val = i.val + 1 := by simpa using added
          refine ih _ (by omega) i' rfl long ?_ h
          rw [added, List.take_add_one, List.take_add_one, same, ha, hb]
      · rename_i less
        have less : p.val.length ≤ i.val := by simpa using less
        simp only [ok.injEq] at step
        subst step h
        rw [List.take_of_length_le less] at same
        exact ⟨fun _ => same ▸ List.take_prefix .., fun _ => rfl⟩
  unfold key_rs.Key.starts_with at h
  simp only at h
  split at h
  · rename_i longer
    have longer : key.val.length < p.val.length := by simpa using longer
    simp only [ok.injEq] at h
    subst h
    exact ⟨nofun, fun h => absurd h.length_le (by omega)⟩
  · rename_i longer
    have longer : p.val.length ≤ key.val.length := by simpa using longer
    exact go _ _ rfl longer (by simp) h

/-- An iterator over all elements of a slice. -/
theorem iter_ok {T : Type} {s : Slice T} {iter : core.slice.iter.Iter T}
    (h : SharedSlice.Insts.CoreIterTraitsCollectIntoIteratorSharedIter.into_iter s = ok iter) : rest iter = s.val := by
  simp only [SharedSlice.Insts.CoreIterTraitsCollectIntoIteratorSharedIter.into_iter, ok.injEq] at h
  subst h; simp [rest]

theorem iter_vec_ok {T : Type} {v : alloc.vec.Vec T} {iter : core.slice.iter.Iter T}
    (h : SharedAVec.Insts.CoreIterTraitsCollectIntoIteratorSharedATIter.into_iter alloc.alloc.Global v = ok iter) : rest iter = v.val := by
  simp only [SharedAVec.Insts.CoreIterTraitsCollectIntoIteratorSharedATIter.into_iter, ok.injEq] at h
  subst h; simp [rest, alloc.vec.Vec.val]

theorem key_eq_ok {a b : key_rs.Key} {result : Bool} (h : key_rs.Key.Insts.CoreCmpPartialEqKey.eq a b = ok result) :
    result = decide (a.val = b.val) := by
  unfold key_rs.Key.Insts.CoreCmpPartialEqKey.eq alloc.vec.partial_eq.PartialEqVec.eq at h
  have all : ∀ (l l' : List String) {result}, l.length = l'.length →
      List.allM (fun (x, y) => alloc.string.String.Insts.CoreCmpPartialEqString.eq x y) (l.zip l') = ok result → result = decide (l = l') := by
    intro l
    induction l with
    | nil =>
      intro l' result same h
      cases l' <;> simp [pure] at same h ⊢; exact h
    | cons x l ih =>
      intro l' result same h
      cases l' with
      | nil => simp at same
      | cons y l' =>
        simp only [List.zip_cons_cons, List.allM, bind_tc_eq, bind_ok_iff, pure_tc_eq,
          alloc.string.String.Insts.CoreCmpPartialEqString.eq, ok.injEq, exists_eq_left'] at h
        by_cases equal : x = y
        · simp only [equal, decide_true] at h
          simpa [equal] using ih l' (by simpa using same) h
        · simp only [equal, decide_false, ok.injEq] at h
          simp [equal, ← h]
  split at h
  · rename_i same; exact all _ _ same h
  · rename_i other
    simp only [ok.injEq] at h
    have : a.val ≠ b.val := fun equal => other (congrArg List.length equal)
    simp [this, ← h]

theorem key_clone_ok {a b : key_rs.Key} (h : key_rs.Key.Insts.CoreCloneClone.clone a = ok b) : b = a := by
  simp only [key_rs.Key.Insts.CoreCloneClone.clone, bind_ok_iff, ok.injEq] at h
  obtain ⟨v, h, rfl⟩ := h
  refine vec_clone_ok (fun a b h => ?_) h
  simpa [alloc.string.String.Insts.CoreCloneClone, alloc.string.String.Insts.CoreCloneClone.clone] using h.symm

/-- A loop over the elements of a slice that returns `true` at the first one for which `f` holds. -/
theorem any_ok {T : Type} {body : core.slice.iter.Iter T → Result (ControlFlow (core.slice.iter.Iter T) Bool)} (f : T → Prop)
    (none : ∀ iter r, rest iter = [] → body iter = ok r → r = .done false)
    (some : ∀ iter r a l, rest iter = a :: l → body iter = ok r → (f a ∧ r = .done true) ∨ (¬ f a ∧ ∃ iter', r = .cont iter' ∧ rest iter' = l))
    {iter : core.slice.iter.Iter T} {result : Bool} (h : loop body iter = ok result) : result = true ↔ ∃ a ∈ rest iter, f a := by
  refine loop_rule h (fun s => (∃ a ∈ rest iter, f a) ↔ ∃ a ∈ rest s, f a) (fun r => r = true ↔ ∃ a ∈ rest iter, f a) (fun s => (rest s).length)
    Iff.rfl fun s x same step => ?_
  cases remaining : rest s with
  | nil => rw [none s x remaining step]; simp only [same, remaining]; simp
  | cons a l =>
    rcases some s x a l remaining step with ⟨holds, rfl⟩ | ⟨other, iter', rfl, rest'⟩
    · simp only [same, remaining]; simp [holds]
    · simp only [same, remaining, rest']; simp [other]

theorem starts_with_any_ok {key : key_rs.Key} {prefixes : Slice key_rs.Key} {result : Bool}
    (h : log_rs.starts_with_any key prefixes = ok result) : result = true ↔ ∃ p ∈ prefixes.val, p.val <+: key.val := by
  simp only [log_rs.starts_with_any, bind_ok_iff] at h
  obtain ⟨iter, started, h⟩ := h
  rw [← iter_ok started]
  refine any_ok _ (fun iter r empty h => ?_) (fun iter r a l remaining h => ?_) h
  all_goals
    simp only [log_rs.starts_with_any_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at h
    obtain ⟨o, iter', next, h⟩ := h
    have ⟨head, tail⟩ := next_ok next
  · rw [empty] at head; subst head; simpa using h.symm
  · rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff] at h
    obtain ⟨b, starts, h⟩ := h
    rw [← starts_with_ok starts]
    cases b <;> simp at h ⊢ <;> subst h <;> simp [tail]

theorem publishes_ok {V : Type} {batch : log_rs.Batch V} {key : key_rs.Key} {result : Bool} (h : log_rs.publishes batch key = ok result) :
    result = true ↔ ∃ event ∈ batch.events.val, event.key.val = key.val := by
  simp only [log_rs.publishes, bind_ok_iff] at h
  obtain ⟨iter, started, h⟩ := h
  rw [← iter_vec_ok started]
  refine any_ok _ (fun iter r empty h => ?_) (fun iter r a l remaining h => ?_) h
  all_goals
    simp only [log_rs.publishes_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at h
    obtain ⟨o, iter', next, h⟩ := h
    have ⟨head, tail⟩ := next_ok next
  · rw [empty] at head; subst head; simpa using h.symm
  · rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff] at h
    obtain ⟨b, equal, h⟩ := h
    have equal := key_eq_ok equal
    cases b <;> simp at h equal ⊢ <;> subst h <;> simp [tail, equal]

/-! ## Operations of maps and sets -/

theorem borrowed_blanket {K : Type} (cmp : K → K → Result Ordering) (k : K) :
    borrowed cmp (core.borrow.Borrow.Blanket K) k = cmp k := by
  funext a; simp [borrowed, core.borrow.Borrow.Blanket.borrow]

section
variable {K V T G : Type} {inst inst' : core.cmp.Ord K} {lt : K → K → Prop} (orders : Orders inst lt)
  {A : core.alloc.AllocatorClone G}
include orders

theorem map_insert_ok {map map' : alloc.collections.btree.map.BTreeMap K V G} {k : K} {v : V} {old}
    (h : alloc.collections.btree.map.BTreeMap.insert A inst map k v = ok (old, map')) (ascending : Ascending lt map.entries) :
    Ascending lt map'.entries ∧ (∀ e, e ∈ map'.entries ↔ e = (k, v) ∨ e ∈ map.entries ∧ e.1 ≠ k) ∧
      ∀ v', old = some v' ↔ (k, v') ∈ map.entries := by
  simp only [alloc.collections.btree.map.BTreeMap.insert, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq] at h
  obtain ⟨_, entries, inserted, rfl, rfl⟩ := h
  exact insertEntry_ok orders inserted ascending

theorem map_remove_ok {map map' : alloc.collections.btree.map.BTreeMap K V G} {k : K} {old}
    (h : alloc.collections.btree.map.BTreeMap.remove A (core.borrow.Borrow.Blanket K) inst' inst map k = ok (old, map'))
    (ascending : Ascending lt map.entries) : Ascending lt map'.entries ∧ ∀ e, e ∈ map'.entries ↔ e ∈ map.entries ∧ e.1 ≠ k := by
  simp only [alloc.collections.btree.map.BTreeMap.remove, borrowed_blanket, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq,
    Prod.mk.injEq] at h
  obtain ⟨_, entries, removed, rfl, rfl⟩ := h
  have ⟨sub, mem⟩ := removeEntry_ok orders removed ascending
  exact ⟨ascending.sublist sub, mem⟩

theorem map_get_ok {map : alloc.collections.btree.map.BTreeMap K V G} {k : K} {found}
    (h : alloc.collections.btree.map.BTreeMap.get A (core.borrow.Borrow.Blanket K) inst' inst map k = ok found)
    (ascending : Ascending lt map.entries) : ∀ v, found = some v ↔ (k, v) ∈ map.entries := by
  simp only [alloc.collections.btree.map.BTreeMap.get, borrowed_blanket] at h
  exact findEntry_ok orders h ascending

theorem set_insert_ok {set set' : alloc.collections.btree.set.BTreeSet K G} {a : K} {isNew}
    (h : alloc.collections.btree.set.BTreeSet.insert A inst set a = ok (isNew, set')) :
    (∀ b, b ∈ set'.elements ↔ b = a ∨ b ∈ set.elements) ∧ (set.elements.Pairwise lt → set'.elements.Pairwise lt) := by
  simp only [alloc.collections.btree.set.BTreeSet.insert, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq] at h
  obtain ⟨old, entries, inserted, rfl, rfl⟩ := h
  constructor
  · generalize set.elements = elements at inserted
    induction elements generalizing entries old with
    | nil => simp only [entriesOf, List.map_nil, insertEntry, ok.injEq, Prod.mk.injEq] at inserted; simp [← inserted.2]
    | cons e elements ih =>
      simp only [entriesOf, List.map_cons, insertEntry, bind_ok_iff] at inserted
      obtain ⟨order, compared, inserted⟩ := inserted
      cases order with
      | lt => simp only [ok.injEq, Prod.mk.injEq] at inserted; simp [← inserted.2]
      | eq =>
        simp only [ok.injEq, Prod.mk.injEq] at inserted
        simp [← inserted.2, orders.ofEq _ _ compared]
      | gt =>
        simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq] at inserted
        obtain ⟨_, entries', inserted, _, rfl⟩ := inserted
        change insertEntry _ _ _ (entriesOf elements) = _ at inserted
        intro b
        have := ih _ entries' inserted b
        simp only [List.map_cons, List.mem_cons, this]; grind
  · intro ascending
    have := (insertEntry_ok orders inserted (by simpa [Ascending, entriesOf, List.pairwise_map] using ascending)).1
    simpa [Ascending, List.pairwise_map] using this

theorem set_contains_ok {borrow : core.borrow.Borrow K K} (borrows : ∀ k, borrow.borrow k = ok k)
    {set : alloc.collections.btree.set.BTreeSet K G} {a : K} {result}
    (h : alloc.collections.btree.set.BTreeSet.contains A borrow inst' inst set a = ok result) : result = true ↔ a ∈ set.elements := by
  have blanket : borrowed inst.cmp borrow a = inst.cmp a := by funext k; simp [borrowed, borrows]
  simp only [alloc.collections.btree.set.BTreeSet.contains, blanket, bind_ok_iff, ok.injEq] at h
  obtain ⟨found, h, rfl⟩ := h
  generalize set.elements = elements at h
  induction elements with
  | nil => simp only [entriesOf, List.map_nil, findEntry, ok.injEq] at h; simp [← h]
  | cons e elements ih =>
    simp only [entriesOf, List.map_cons, findEntry, bind_ok_iff] at h
    obtain ⟨order, compared, h⟩ := h
    change (match order with | .eq => _ | _ => findEntry _ (entriesOf elements)) = _ at h
    cases order with
    | eq => simp only [ok.injEq] at h; simp [← h, orders.ofEq _ _ compared]
    | lt => have := orders.ne (orders.ofLt _ _ compared); simp [ih h, this]
    | gt => have := (orders.ne (orders.ofGt _ _ compared)).symm; simp [ih h, this]
end

end Locket.Code
