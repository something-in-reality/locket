import Locket.Code.Append

/-!
# `expired`

What remains has every current event, and a removal remains if an event of its key does.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (Ordered historyOf batchesOf upto Keeps endOf)

variable {V : Type} {value : V → Value} {clone : core.clone.Clone V} {log log' : log_rs.Log V} {process : Protocol.Process}
  {known : List Ordered}

theorem insert_all_ok {iter : core.slice.iter.Iter key_rs.Position} {set set' : alloc.collections.btree.set.BTreeSet key_rs.Position alloc.alloc.Global}
    (h : log_rs.Log.expired_loop0_loop0 iter set = ok set') : ∀ a ∈ set.elements, a ∈ set'.elements := by
  refine loop_rule h (fun s => ∀ a ∈ set.elements, a ∈ s.2.elements) (fun s => ∀ a ∈ set.elements, a ∈ s.elements)
    (fun s => (rest s.1).length) (fun _ h => h) fun (iter', set₁) x more step => ?_
  simp only [log_rs.Log.expired_loop0_loop0.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_ok called
  cases remaining : rest iter' with
  | nil =>
    rw [remaining] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    subst step; exact more
  | cons a l =>
    rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
    obtain ⟨_, set₂, inserted, step⟩ := step
    subst step
    have ⟨mem, _⟩ := set_insert_ok position_orders inserted
    exact ⟨fun a member => (mem a).2 (.inr (more a member)), by simp [tail]⟩

theorem retention_pos {r : Std.U64} (h : log_rs.RETENTION = ok r) : 0 < r.val := by
  simp only [log_rs.RETENTION, log_rs.DAY, bind_ok_iff] at h
  obtain ⟨day, ⟨minutes, h₁, seconds, h₂, h₃⟩, h⟩ := h
  have h₁ := mul_ok h₁; have h₂ := mul_ok h₂; have h₃ := mul_ok h₃; have h := mul_ok h
  simp at h₁ h₂ h₃ h; omega

/-- The last event of each key is needed, unless it is a removal. -/
theorem needed_ok {start : Std.U64} (early : start.val < core.num.U64.MAX.val) {count : Std.Usize} {self : log_rs.Log V} {needed : alloc.collections.btree.set.BTreeSet key_rs.Position alloc.alloc.Global}
    (h : log_rs.Log.expired_loop0 log start ⟨[]⟩ ⟨[]⟩ count = ok (self, needed)) :
    self = log ∧ ∀ before event later, log.events.val.take count.val = before ++ event :: later →
      (∀ other ∈ later, other.event.key ≠ event.event.key) → event.event.is_removal = false → event.position ∈ needed.elements := by
  refine loop_rule h (fun (needed, next, index) => index.val ≤ count.val ∧
      Ascending (fun a b : key_rs.Key => a.val < b.val) next.entries ∧
      (∀ e ∈ next.entries, ∃ event ∈ (log.events.val.take count.val).drop index.val, event.event.key = e.1) ∧
      ∀ before event later, log.events.val.take count.val = before ++ event :: later → index.val ≤ before.length →
        (∀ other ∈ later, other.event.key ≠ event.event.key) → event.event.is_removal = false → event.position ∈ needed.elements)
    (fun (self, needed) => self = log ∧ ∀ before event later, log.events.val.take count.val = before ++ event :: later →
      (∀ other ∈ later, other.event.key ≠ event.event.key) → event.event.is_removal = false → event.position ∈ needed.elements)
    (fun s => s.2.2.val) ⟨Nat.le_refl _, .nil, by simp, fun before event later split less => ?_⟩ ?_
  · have := congrArg List.length split; simp at this; omega
  rintro ⟨needed, next, index⟩ x ⟨less, ascending, keys, all⟩ step
  simp only [log_rs.Log.expired_loop0.body] at step
  split at step
  · rename_i positive
    simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨index', subtracted, o, read, k, cloned, old, next', inserted, last, unwrapped, step⟩ := step
    cases key_clone_ok cloned
    have subtracted := sub_ok subtracted
    have there := index_ok read
    have ⟨ascending', mem, found⟩ := map_insert_ok key_orders inserted ascending
    simp only [lift, ok.injEq] at unwrapped
    have positive : 0 < index.val := by simpa using positive
    have one : (1#usize : Std.Usize).val = 1 := rfl
    have inside : (log.events.val.take count.val)[index'.val]? = some o := by rw [List.getElem?_take, ite_eq_left (by omega), there]
    have split : (log.events.val.take count.val).drop index'.val = o :: (log.events.val.take count.val).drop index.val := by
      rw [List.drop_eq_getElem?_toList_append, inside]
      simp only [Option.toList_some, List.singleton_append, List.cons.injEq, true_and]
      congr 1; omega
    -- The set has the event if it is the last of its key and no removal, and what it had.
    have result : ∃ needed', x = .cont (needed', next', index') ∧ (∀ a ∈ needed.elements, a ∈ needed'.elements) ∧
        (old = none → o.event.is_removal = false → o.position ∈ needed'.elements) := by
      split at step
      · split at step
        · rename_i removal
          split at step
          · simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
            obtain ⟨_, needed₁, added, iter, _, needed₂, named, rfl⟩ := step
            have mem := (set_insert_ok position_orders added).1; have more := insert_all_ok named
            exact ⟨_, rfl, fun a h => more a ((mem a).2 (.inr h)), fun _ h => absurd removal (by simp [h])⟩
          · simp only [ok.injEq] at step
            exact ⟨_, step.symm, fun _ h => h, fun _ h => absurd removal (by simp [h])⟩
        · simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
          obtain ⟨_, needed₁, added, iter, _, needed₂, named, rfl⟩ := step
          have mem := (set_insert_ok position_orders added).1; have more := insert_all_ok named
          exact ⟨_, rfl, fun a h => more a ((mem a).2 (.inr h)), fun _ _ => more _ ((mem _).2 (.inl rfl))⟩
      · rename_i early'
        simp only [ok.injEq] at step
        refine ⟨_, step.symm, fun _ h => h, fun none _ => absurd ?_ early'⟩
        rw [← unwrapped, none]
        exact early
    obtain ⟨needed', rfl, more, new⟩ := result
    refine ⟨⟨by omega, ascending', fun e member => ?_, fun before event later equal less' last kept => ?_⟩, by dsimp only; omega⟩
    · rw [split]
      rcases (mem e).1 member with rfl | ⟨member, _⟩
      · exact ⟨o, by simp, rfl⟩
      · obtain ⟨event, member, same⟩ := keys e member; exact ⟨event, by simp [member], same⟩
    · by_cases old' : index.val ≤ before.length
      · exact more _ (all before event later equal old' last kept)
      · have length : before.length = index'.val := by omega
        have dropped : (log.events.val.take count.val).drop index'.val = event :: later := by rw [equal, ← length]; simp
        rw [split] at dropped
        cases dropped
        refine new ?_ kept
        cases old with
        | none => rfl
        | some time =>
          obtain ⟨other, member, same⟩ := keys _ ((found time).1 rfl)
          exact absurd same (last other member)
  · rename_i zero
    simp only [ok.injEq] at step
    subst step
    exact ⟨rfl, fun before event later split => all before event later split (by
      have : index.val = 0 := by simpa using zero
      omega)⟩

/-- An expired event is not needed, and a removal expires with what is before it. `more` are the expired positions. -/
def Expires (needed expired : key_rs.Position → Prop) (events : List (log_rs.Ordered V)) : Prop :=
  (∀ a, expired a → ∃ event ∈ events, event.position = a) ∧
  ∀ before event later, events = before ++ event :: later → expired event.position → ¬ needed event.position ∧
    (event.event.is_removal = true → ∀ other ∈ before, other.event.key = event.event.key → expired other.position)

theorem expires_ok {needed : alloc.collections.btree.set.BTreeSet key_rs.Position alloc.alloc.Global} {iter : core.slice.iter.Iter (log_rs.Ordered V)}
    (sorted : IsSorted (rest iter)) {result} (h : log_rs.Log.expired_loop1 iter needed ⟨[]⟩ ⟨[]⟩ = ok result) :
    Expires (· ∈ needed.elements) (· ∈ result.elements) (rest iter) := by
  let P : core.slice.iter.Iter (log_rs.Ordered V) × alloc.collections.btree.set.BTreeSet key_rs.Position alloc.alloc.Global ×
      alloc.collections.btree.set.BTreeSet key_rs.Key alloc.alloc.Global → Prop := fun (iter', expired, keys) =>
    ∃ done, rest iter = done ++ rest iter' ∧ Expires (· ∈ needed.elements) (· ∈ expired.elements) done ∧
      ∀ event ∈ done, event.position ∉ expired.elements → event.event.key ∈ keys.elements
  refine loop_rule h P (fun expired => Expires (· ∈ needed.elements) (· ∈ expired.elements) (rest iter)) (fun s => (rest s.1).length)
    ⟨[], rfl, ⟨by simp, by simp⟩, by simp⟩ ?_
  rintro ⟨iter', expired, keys⟩ x ⟨done, split, ⟨inside, holds⟩, kept⟩ step
  simp only [log_rs.Log.expired_loop1.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_ok called
  cases remaining : rest iter' with
  | nil =>
    rw [remaining] at head split; subst head
    simp only [List.head?_nil, ok.injEq] at step
    subst step
    rw [split, List.append_nil]; exact ⟨inside, holds⟩
  | cons event l =>
    rw [remaining] at head tail split; subst head
    have fresh : event.position ∉ expired.elements := fun member => by
      obtain ⟨other, member, same⟩ := inside _ member
      have := (List.pairwise_append.1 (split ▸ sorted)).2.2 other member event (by simp)
      rw [same] at this; omega
    simp only [List.head?_cons, bind_ok_iff] at step
    obtain ⟨b, contained, step⟩ := step
    have contained := set_contains_ok position_orders (fun _ => rfl) contained
    -- The event is kept.
    have keep : ∀ keys', (∀ a, a ∈ keys'.elements ↔ a = event.event.key ∨ a ∈ keys.elements) → P (next, expired, keys') := by
      refine fun keys' mem => ⟨done ++ [event], by simp [split, tail], ⟨fun a h => ?_, fun before e later equal gone => ?_⟩, fun e member there => ?_⟩
      · obtain ⟨e, member, same⟩ := inside a h; exact ⟨e, List.mem_append_left _ member, same⟩
      · rcases List.eq_nil_or_concat later with rfl | ⟨later, z, rfl⟩
        · cases (List.append_inj' equal rfl).2; exact absurd gone fresh
        · rw [List.concat_eq_append, ← List.cons_append, ← List.append_assoc] at equal
          exact holds before e later (List.append_inj' equal rfl).1 gone
      · rcases List.mem_append.1 member with member | member
        · exact (mem _).2 (.inr (kept e member there))
        · cases List.mem_singleton.1 member; exact (mem _).2 (.inl rfl)
    -- The event expires.
    have drop : ∀ expired', (∀ a, a ∈ expired'.elements ↔ a = event.position ∨ a ∈ expired.elements) → event.position ∉ needed.elements →
        (event.event.is_removal = true → event.event.key ∉ keys.elements) → P (next, expired', keys) := by
      refine fun expired' mem other none => ⟨done ++ [event], by simp [split, tail], ⟨fun a h => ?_, fun before e later equal gone => ?_⟩, fun e member there => ?_⟩
      · rcases (mem a).1 h with rfl | h
        · exact ⟨event, by simp, rfl⟩
        · obtain ⟨e, member, same⟩ := inside a h; exact ⟨e, List.mem_append_left _ member, same⟩
      · rcases List.eq_nil_or_concat later with rfl | ⟨later, z, rfl⟩
        · have ⟨same, last⟩ := List.append_inj' equal rfl
          cases last; subst same
          refine ⟨other, fun removal e' member same => Classical.byContradiction fun stays => none removal ?_⟩
          rw [← same]
          exact kept e' member fun h => stays ((mem _).2 (.inr h))
        · rw [List.concat_eq_append, ← List.cons_append, ← List.append_assoc] at equal
          have equal := (List.append_inj' equal rfl).1
          have member : e ∈ done := by rw [equal]; simp
          have old := ((mem _).1 gone).resolve_left fun same => by
            have := (List.pairwise_append.1 (split ▸ sorted)).2.2 e member event (by simp)
            rw [same] at this; omega
          have ⟨needless, before'⟩ := holds before e later equal old
          exact ⟨needless, fun removal e' member same => (mem _).2 (.inr (before' removal e' member same))⟩
      · rcases List.mem_append.1 member with member | member
        · exact kept e member fun h => there ((mem _).2 (.inr h))
        · cases List.mem_singleton.1 member; exact absurd ((mem _).2 (.inl rfl)) there
    have less : (rest next).length < (event :: l).length := by simp [tail]
    split at step
    · simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
      obtain ⟨_, keys', inserted, rfl⟩ := step
      exact ⟨keep _ (set_insert_ok key_ref_orders inserted).1, less⟩
    · rename_i needless
      have needless := mt contained.2 needless
      split at step
      · rename_i removal
        simp only [bind_ok_iff] at step
        obtain ⟨b, contained, step⟩ := step
        have contained := set_contains_ok key_orders (fun _ => rfl) contained
        split at step
        · simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
          obtain ⟨_, keys', inserted, rfl⟩ := step
          exact ⟨keep _ (set_insert_ok key_ref_orders inserted).1, less⟩
        · rename_i none
          simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
          obtain ⟨_, expired', inserted, rfl⟩ := step
          exact ⟨drop _ (set_insert_ok position_orders inserted).1 needless fun _ => mt contained.2 none, less⟩
      · rename_i value
        simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
        obtain ⟨_, expired', inserted, rfl⟩ := step
        exact ⟨drop _ (set_insert_ok position_orders inserted).1 needless fun removal => absurd removal value, less⟩

theorem findRev_none {l : Log} {key : Key} (other : ∀ event ∈ l, event.1.key ≠ key) : l.findRev? (·.1.key = key) = none := by
  rw [List.findRev?_eq_find?_reverse, List.find?_eq_none]; simpa using other

theorem findRev_last {before later : Log} {event : Locket.Event × Nat} (last : ∀ other ∈ later, other.1.key ≠ event.1.key) :
    (before ++ event :: later).findRev? (·.1.key = event.1.key) = some event := by
  rw [show before ++ event :: later = (before ++ [event]) ++ later by simp, Protocol.findRev_append, findRev_none last,
    Protocol.findRev_append]
  simp [List.findRev?_eq_find?_reverse]

/-- The last event that has a property. -/
theorem exists_last {α} (p : α → Prop) : ∀ l : List α, (∀ a ∈ l, ¬ p a) ∨
    ∃ before a later, l = before ++ a :: later ∧ p a ∧ ∀ b ∈ later, ¬ p b := by
  intro l
  induction l with
  | nil => simp
  | cons a l ih =>
    rcases ih with none | ⟨before, b, later, rfl, holds, last⟩
    · by_cases holds : p a
      · exact .inr ⟨[], a, l, rfl, holds, none⟩
      · exact .inl (by simpa [holds] using none)
    · exact .inr ⟨a :: before, b, later, rfl, holds, last⟩

/-- The events up to a position without the expired ones keep what a compaction has to keep. -/
theorem expired_ok {time : Std.U64} {last : key_rs.Position} {expired : alloc.collections.btree.set.BTreeSet key_rs.Position alloc.alloc.Global}
    (sorted : IsSorted log.events.val) (h : log_rs.Log.expired clone log time last = ok expired) :
    (∀ a ∈ expired.elements, a.val ≤ last.val) ∧
    Keeps (viewLog value (log.events.val.filter (·.position.val ≤ last.val)))
      (viewLog value ((log.events.val.filter (·.position.val ≤ last.val)).filter (·.position ∉ expired.elements))) := by
  simp only [log_rs.Log.expired, bind_ok_iff, Prod.exists, uncurry_apply_pair, alloc.collections.btree.set.BTreeSetTGlobal.new,
    alloc.collections.btree.map.BTreeMapKVGlobal.new, ok.injEq, exists_eq_left'] at h
  obtain ⟨retention, h₁, start, h₂, count, index, self, needed, loop₀, s, range, iter, started, loop₁⟩ := h
  have ⟨take, _⟩ := following_index_ok index sorted
  have start_ : start.val < core.num.U64.MAX.val := by
    have := retention_pos h₁
    simp only [lift, ok.injEq] at h₂
    subst h₂
    simp only [core.num.U64.saturating_sub, UScalar.saturating_sub]
    have less : (BitVec.ofNat UScalarTy.U64.numBits (max 0 (time.val - retention.val))).toNat ≤ time.val - retention.val := by
      rw [BitVec.toNat_ofNat, Nat.zero_max]; exact Nat.mod_le ..
    have bound := time.bv.isLt
    change _ < 2 ^ 64 at bound
    change (BitVec.ofNat UScalarTy.U64.numBits (max 0 (time.val - retention.val))).toNat < 2 ^ 64 - 1
    change time.val < 2 ^ 64 at bound
    omega
  obtain ⟨equal, needs⟩ := needed_ok start_ loop₀
  subst equal
  have same : rest iter = self.events.val.filter (·.position.val ≤ last.val) := by rw [iter_ok started, (range_to_ok range).2, take]
  have ⟨inside, expires⟩ := expires_ok (by rw [same]; exact List.Pairwise.filter _ sorted) loop₁
  rw [take] at needs
  rw [same] at inside expires
  refine ⟨fun a member => ?_, ?_⟩
  · obtain ⟨event, there, rfl⟩ := inside a member; simpa using (List.mem_filter.1 there).2
  generalize self.events.val.filter (·.position.val ≤ last.val) = events at *
  refine ⟨List.Sublist.map _ List.filter_sublist, fun key => ?_⟩
  rcases exists_last (fun event : log_rs.Ordered V => event.event.key.val = key) events with none | ⟨before, event, later, split, holds, last⟩
  · left
    rw [findRev_none, findRev_none]
    · intro e member; obtain ⟨e, there, rfl⟩ := List.mem_map.1 member; exact none e there
    · intro e member; obtain ⟨e, there, rfl⟩ := List.mem_map.1 member; exact none e (List.mem_filter.1 there).1
  · subst holds
    have whole : (viewLog value events).findRev? (·.1.key = event.event.key.val) = some (view value event) := by
      rw [split, viewLog, List.map_append, List.map_cons]
      refine findRev_last (event := view value event) fun e member => ?_
      obtain ⟨e, there, rfl⟩ := List.mem_map.1 member; exact last e there
    by_cases gone : event.position ∈ expired.elements
    · right
      have ⟨needless, before'⟩ := expires before event later split gone
      have removal : event.event.is_removal = true := by
        rw [← Bool.not_eq_false]
        exact fun value => needless (needs before event later split (fun e member same => last e member (congrArg _ same)) value)
      refine ⟨by rw [Log.current, whole]; simp [view, viewEvent, removal], findRev_none fun e member same => ?_⟩
      obtain ⟨e, there, rfl⟩ := List.mem_map.1 member
      have ⟨member, stays⟩ := List.mem_filter.1 there
      have stays : e.position ∉ expired.elements := by simpa using stays
      have same : e.event.key = event.event.key := key_ext same
      rw [split, List.mem_append, List.mem_cons] at member
      rcases member with member | rfl | member
      · exact stays (before' removal e member same)
      · exact stays gone
      · exact last e member (congrArg _ same)
    · left
      rw [whole, split, List.filter_append, List.filter_cons_of_pos (by simpa using gone), viewLog, List.map_append, List.map_cons]
      refine findRev_last (event := view value event) fun e member => ?_
      obtain ⟨e, there, rfl⟩ := List.mem_map.1 member; exact last e (List.mem_filter.1 there).1

end Locket.Code
