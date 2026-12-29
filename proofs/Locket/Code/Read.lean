import Locket.Code.Represents

/-!
# `current` and `following`

They return the events of the log up to a position whose keys have one of the prefixes: the current ones, or those after another
position.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (upto)

variable {V : Type} {value : V → Value} {clone : core.clone.Clone V} {log : log_rs.Log V}

def hasPrefix (prefixes : Slice key_rs.Key) (key : Key) : Bool := prefixes.val.any (·.val.isPrefixOf key)

theorem hasPrefix_iff {prefixes : Slice key_rs.Key} {key : Key} : hasPrefix prefixes key = true ↔ ∃ p ∈ prefixes.val, p.val <+: key := by
  simp [hasPrefix]

theorem following_ok (clones : Clones clone) (sorted : IsSorted log.events.val) (less : ∀ event ∈ log.events.val, event.position.val ≤ log.position.val)
    {prefixes : Slice key_rs.Key} {start : key_rs.Position} {page} (h : log_rs.Log.following clone log prefixes start = ok page) :
    page.position.val ≤ log.position.val ∧ viewLog value page.events.val =
      (upto page.position.val (viewLog value log.events.val)).filter fun event => start.val < event.2 ∧ hasPrefix prefixes event.1.key := by
  simp only [log_rs.Log.following, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at h
  obtain ⟨i, index, s, range, iter, started, v, p, found, rfl⟩ := h
  have later := (range_ok range).2
  rw [(following_index_ok index sorted).2] at later
  have selected : p.val ≤ log.position.val ∧ v.val = (log.events.val.filter (start.val < ·.position.val)).filter
      fun event => event.position.val ≤ p.val ∧ hasPrefix prefixes event.event.key.val := by
    rw [← later, ← iter_ok started]
    have sorted : IsSorted (rest iter) := by rw [iter_ok started, later]; exact List.Pairwise.filter _ sorted
    have less : ∀ event ∈ rest iter, event.position.val ≤ log.position.val := fun event member => by
      rw [iter_ok started, later] at member; exact less event (List.mem_filter.1 member).1
    refine loop_rule found (fun (iter', v') => ∃ done, rest iter = done ++ rest iter' ∧ v'.val = done.filter fun event => hasPrefix prefixes event.event.key.val)
      (fun (v, p) => p.val ≤ log.position.val ∧ v.val = (rest iter).filter fun event => event.position.val ≤ p.val ∧ hasPrefix prefixes event.event.key.val)
      (fun s => (rest s.1).length) ⟨[], rfl, by simp⟩ fun (iter', v') x ⟨done, split, same⟩ step => ?_
    simp only [log_rs.Log.following_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨o, next, called, step⟩ := step
    have ⟨head, tail⟩ := next_ok called
    cases remaining : rest iter' with
    | nil =>
      rw [remaining] at head split; subst head
      simp only [List.head?_nil, ok.injEq] at step; subst step
      rw [List.append_nil] at split
      refine ⟨Nat.le_refl _, ?_⟩
      rw [same, split]
      exact List.filter_congr fun event member => by simp [less event (split ▸ member)]
    | cons event l =>
      rw [remaining] at head tail split; subst head
      simp only [List.head?_cons, bind_ok_iff] at step
      obtain ⟨b, isPrefix, step⟩ := step
      have isPrefix := (starts_with_any_ok isPrefix).trans hasPrefix_iff.symm
      split at step
      · rename_i yes
        have yes := isPrefix.1 yes
        simp only [bind_ok_iff] at step
        obtain ⟨copy, cloned, v'', pushed, step⟩ := step
        cases ordered_clones clones _ _ cloned
        have pushed := push_ok pushed
        split at step <;> simp only [ok.injEq] at step <;> subst step
        · refine ⟨less event (by rw [split]; simp), ?_⟩
          rw [split] at sorted ⊢
          have ⟨_, after, before⟩ := List.pairwise_append.1 sorted
          have after := (List.pairwise_cons.1 after).1
          have none : l.filter (fun e => decide (e.position.val ≤ event.position.val ∧ hasPrefix prefixes e.event.key.val = true)) = [] :=
            List.filter_eq_nil_iff.2 fun other member => by have := after other member; simp; omega
          have all : done.filter (fun e => decide (e.position.val ≤ event.position.val ∧ hasPrefix prefixes e.event.key.val = true)) =
              done.filter fun e => hasPrefix prefixes e.event.key.val := List.filter_congr fun other member => by
            have := before other member event (by simp)
            have less : other.position.val ≤ event.position.val := Nat.le_of_lt this
            simp [less]
          rw [pushed, same, List.filter_append, List.filter_cons_of_pos (by simp [yes]), none, all]
        · exact ⟨⟨done ++ [event], by simp [split, tail], by rw [pushed, same]; simp [yes]⟩, by simp [tail]⟩
      · rename_i no
        simp only [ok.injEq] at step; subst step
        have no : hasPrefix prefixes event.event.key.val = false := by simpa using mt isPrefix.2 no
        exact ⟨⟨done ++ [event], by simp [split, tail], by rw [same]; simp [no]⟩, by simp [tail]⟩
  refine ⟨selected.1, ?_⟩
  simp only [selected.2, viewLog, upto, List.filter_map, List.filter_filter]
  refine congrArg _ (List.filter_congr fun event _ => ?_)
  simp only [Function.comp_apply, view, viewEvent]
  by_cases a : event.position.val ≤ p.val <;> by_cases b : start.val < event.position.val <;> simp [a, b]

/-! ## `current` -/

theorem range_from_ok {map : alloc.collections.btree.map.BTreeMap key_rs.Key key_rs.Position alloc.alloc.Global} {k : key_rs.Key} {iter}
    (h : alloc.collections.btree.map.BTreeMap.range alloc.alloc.Global.Insts.CoreAllocAllocatorClone key_rs.Key.Insts.CoreCmpOrd
      (core.borrow.Borrow.Blanket key_rs.Key) key_rs.Key.Insts.CoreCmpOrd (core.ops.range.RangeFrom.Insts.CoreOpsRangeRangeBounds key_rs.Key)
      map { start := k } = ok iter) : iter.entries = map.entries.filter fun e => ¬ e.1.val < k.val := by
  have go : ∀ (l done : List (key_rs.Key × key_rs.Position)) {l'},
      List.filterAuxM (fun e => isInside key_rs.Key.Insts.CoreCmpOrd.cmp (.Included k) .Unbounded e.1) l done = ok l' →
      l' = (l.filter fun e => ¬ e.1.val < k.val).reverse ++ done := by
    intro l
    induction l with
    | nil => intro done l' h; simpa [List.filterAuxM, pure] using h.symm
    | cons e l ih =>
      intro done l' h
      simp only [List.filterAuxM, bind_tc_eq, bind_ok_iff, isInside, ok.injEq] at h
      obtain ⟨b, ⟨after, ⟨order, compared, rfl⟩, before, rfl, rfl⟩, h⟩ := h
      have := ih _ h
      have same : decide (order ≠ .gt) = decide (¬ e.1.val < k.val) := by
        refine decide_eq_decide.2 (not_congr ⟨fun gt => key_orders.ofGt _ _ (gt ▸ compared), fun less => ?_⟩)
        cases order with
        | gt => rfl
        | eq => cases key_orders.ofEq _ _ compared; exact absurd less (List.lt_irrefl _)
        | lt => exact absurd (List.lt_trans less (key_orders.ofLt _ _ compared)) (List.lt_irrefl _)
      rw [this, same, Bool.and_true]
      by_cases less : e.1.val < k.val
      · rw [List.filter_cons_of_neg (by simpa using less)]; simp [less]
      · rw [List.filter_cons_of_pos (by simpa using less)]; simp [less]
  simp only [alloc.collections.btree.map.BTreeMap.range, core.ops.range.RangeFrom.Insts.CoreOpsRangeRangeBounds.start_bound,
    core.ops.range.RangeFrom.Insts.CoreOpsRangeRangeBounds.end_bound, core.borrow.Borrow.Blanket.borrow, List.filterM, bind_tc_eq, bind_ok_iff, ok.injEq,
    bind_ok, pure_tc_eq] at h
  obtain ⟨_, ⟨entries, kept, rfl⟩, rfl⟩ := h
  simp [go _ [] kept]

/-- The positions of the current events with a prefix are added. -/
theorem add_current_ok (ascending : Ascending (fun a b : key_rs.Key => a.val < b.val) log.current.entries) {p : key_rs.Key} {positions positions'}
    (h : log_rs.Log.add_current clone log p positions = ok positions') :
    (∀ n, n ∈ positions'.elements ↔ n ∈ positions.elements ∨ ∃ key, (key, n) ∈ log.current.entries ∧ p.val <+: key.val) ∧
      (positions.elements.Pairwise (·.val < ·.val) → positions'.elements.Pairwise (·.val < ·.val)) := by
  simp only [log_rs.Log.add_current, bind_ok_iff] at h
  obtain ⟨k, cloned, iter, range, h⟩ := h
  cases key_clone_ok cloned
  have range := range_from_ok range
  have narrow : ∀ n, (∃ key, (key, n) ∈ log.current.entries ∧ p.val <+: key.val) ↔ ∃ key, (key, n) ∈ iter.entries ∧ p.val <+: key.val := fun n => by
    rw [range]
    exact exists_congr fun key => ⟨fun ⟨member, h⟩ => ⟨List.mem_filter.2 ⟨member, by simpa using prefix_le h⟩, h⟩, fun ⟨member, h⟩ => ⟨(List.mem_filter.1 member).1, h⟩⟩
  have ascending : Ascending (fun a b : key_rs.Key => a.val < b.val) iter.entries := by rw [range]; exact List.Pairwise.filter _ ascending
  have least : ∀ e ∈ iter.entries, ¬ e.1.val < p.val := fun e member => by rw [range] at member; simpa using (List.mem_filter.1 member).2
  simp only [narrow]
  refine loop_rule h (fun (iter', positions') => ∃ done, iter.entries = done ++ iter'.entries ∧
      (∀ n, n ∈ positions'.elements ↔ n ∈ positions.elements ∨ ∃ key, (key, n) ∈ done ∧ p.val <+: key.val) ∧
      (positions.elements.Pairwise (·.val < ·.val) → positions'.elements.Pairwise (·.val < ·.val)))
    (fun positions' => (∀ n, n ∈ positions'.elements ↔ n ∈ positions.elements ∨ ∃ key, (key, n) ∈ iter.entries ∧ p.val <+: key.val) ∧
      (positions.elements.Pairwise (·.val < ·.val) → positions'.elements.Pairwise (·.val < ·.val)))
    (fun s => s.1.entries.length) ⟨[], rfl, by simp, fun h => h⟩ fun (iter', positions₁) x ⟨done, split, mem, order⟩ step => ?_
  simp only [log_rs.Log.add_current_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq,
    alloc.collections.btree.map.Range.Insts.CoreIterTraitsIteratorIteratorPairSharedAKSharedAV.next] at step
  obtain ⟨o, next, ⟨rfl, rfl⟩, step⟩ := step
  cases remaining : iter'.entries with
  | nil =>
    simp only [remaining, List.head?_nil, ok.injEq] at step; subst step
    rw [remaining, List.append_nil] at split
    exact ⟨split ▸ mem, order⟩
  | cons entry l =>
    obtain ⟨key, n⟩ := entry
    rw [remaining] at split
    rw [remaining] at step
    replace step : Std.bind (key_rs.Key.starts_with key p) _ = ok x := step
    obtain ⟨b, isPrefix, step⟩ := bind_ok_iff.1 step
    have isPrefix := starts_with_ok isPrefix
    split at step
    · rename_i yes
      simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
      obtain ⟨_, positions₂, inserted, rfl⟩ := step
      have ⟨mem', order'⟩ := set_insert_ok position_orders inserted
      refine ⟨⟨done ++ [(key, n)], by simp [split], fun m => ?_, fun h => order' (order h)⟩, by simp⟩
      rw [mem', mem]
      have := isPrefix.1 yes
      constructor
      · rintro (rfl | h | ⟨k, member, h⟩)
        · exact .inr ⟨key, by simp, this⟩
        · exact .inl h
        · exact .inr ⟨k, List.mem_append_left _ member, h⟩
      · rintro (h | ⟨k, member, h⟩)
        · exact .inr (.inl h)
        · rcases List.mem_append.1 member with member | member
          · exact .inr (.inr ⟨k, member, h⟩)
          · simp at member; exact .inl member.2
    · rename_i no
      simp only [ok.injEq] at step; subst step
      have no := mt isPrefix.2 no
      refine ⟨fun m => (mem m).trans (or_congr_right ⟨fun ⟨k, member, h⟩ => ⟨k, by rw [split]; exact List.mem_append_left _ member, h⟩, fun ⟨k, member, h⟩ => ?_⟩), order⟩
      rw [split] at member ascending
      rcases List.mem_append.1 member with member | member
      · exact ⟨k, member, h⟩
      · rcases List.mem_cons.1 member with equal | member
        · cases equal; exact absurd h no
        · have := (List.pairwise_cons.1 (List.pairwise_append.1 ascending).2.1).1 _ member
          exact absurd (prefix_between (least (key, n) (by rw [split]; simp)) this h) no

theorem sorted_unique {events : List (log_rs.Ordered V)} (sorted : IsSorted events) {a b : log_rs.Ordered V} (ha : a ∈ events) (hb : b ∈ events)
    (same : a.position.val = b.position.val) : a = b := by
  induction events with
  | nil => simp at ha
  | cons e l ih =>
    have ⟨later, sorted⟩ := List.pairwise_cons.1 sorted
    rcases List.mem_cons.1 ha with rfl | ha' <;> rcases List.mem_cons.1 hb with rfl | hb'
    · rfl
    · have := later b hb'; omega
    · have := later a ha'; omega
    · exact ih sorted ha' hb'

theorem sorted_ext {a b : List (log_rs.Ordered V)} (ha : IsSorted a) (hb : IsSorted b) (same : ∀ event, event ∈ a ↔ event ∈ b) : a = b := by
  have nodup : ∀ {l : List (log_rs.Ordered V)}, IsSorted l → l.Nodup := fun h =>
    List.Pairwise.imp (fun less equal => by subst equal; exact Nat.lt_irrefl _ less) h
  exact ((List.perm_ext_iff_of_nodup (nodup ha) (nodup hb)).2 same).eq_of_pairwise (fun _ _ _ _ x y => absurd x (Nat.lt_asymm y)) ha hb

/-- A current value is that of an event of the log. -/
theorem mem_current_key {events : List (log_rs.Ordered V)} {key : Key} {v : Value} {n : Nat} (h : (viewLog value events).current key = some (v, n)) :
    ∃ event ∈ events, event.position.val = n ∧ event.event.key.val = key := by
  unfold Log.current at h
  cases found : (viewLog value events).findRev? (·.1.key = key) with
  | none => rw [found] at h; simp at h
  | some last =>
    rw [found] at h
    rw [List.findRev?_eq_find?_reverse] at found
    have member := List.mem_reverse.1 (List.mem_of_find?_eq_some found)
    have isKey := List.find?_some found
    obtain ⟨event, inside, rfl⟩ := List.mem_map.1 member
    refine ⟨event, inside, ?_, of_decide_eq_true isKey⟩
    simp only [Option.bind_some, view, Option.map_eq_some_iff, Prod.mk.injEq] at h
    obtain ⟨_, _, _, same⟩ := h; exact same

/-- `current` returns the current events. -/
theorem current_ok (clones : Clones clone) (sorted : IsSorted log.events.val) (isIndex : IsIndex log.current.entries (viewLog value log.events.val))
    {prefixes : Slice key_rs.Key} {page} (h : log_rs.Log.impl.current clone log prefixes = ok page) :
    page.position = log.position ∧ viewLog value page.events.val =
      (viewLog value log.events.val).filter fun event => (viewLog value log.events.val).isCurrent event.1 event.2 ∧ hasPrefix prefixes event.1.key := by
  simp only [log_rs.Log.impl.current, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, alloc.collections.btree.set.BTreeSetTGlobal.new,
    exists_eq_left', alloc.collections.btree.set.BTreeSet.Insts.CoreIterTraitsCollectIntoIteratorTIntoIter.into_iter] at h
  obtain ⟨iter, started, positions, added, self, events, copied, rfl⟩ := h
  have ⟨mem, order⟩ : (∀ n, n ∈ positions.elements ↔ ∃ key, (key, n) ∈ log.current.entries ∧ ∃ p ∈ rest iter, p.val <+: key.val) ∧
      positions.elements.Pairwise (·.val < ·.val) := by
    refine loop_rule added (fun (iter', positions') => ∃ done, rest iter = done ++ rest iter' ∧
        (∀ n, n ∈ positions'.elements ↔ ∃ key, (key, n) ∈ log.current.entries ∧ ∃ p ∈ done, p.val <+: key.val) ∧ positions'.elements.Pairwise (·.val < ·.val))
      (fun positions' => (∀ n, n ∈ positions'.elements ↔ ∃ key, (key, n) ∈ log.current.entries ∧ ∃ p ∈ rest iter, p.val <+: key.val) ∧
        positions'.elements.Pairwise (·.val < ·.val))
      (fun s => (rest s.1).length) ⟨[], rfl, by simp, by simp⟩ fun (iter', positions') x ⟨done, split, mem, order⟩ step => ?_
    simp only [log_rs.Log.impl.current_loop0.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨o, next, called, step⟩ := step
    have ⟨head, tail⟩ := next_ok called
    cases remaining : rest iter' with
    | nil =>
      rw [remaining] at head split; subst head
      simp only [List.head?_nil, ok.injEq] at step; subst step
      rw [List.append_nil] at split
      exact ⟨split ▸ mem, order⟩
    | cons p l =>
      rw [remaining] at head tail split; subst head
      simp only [List.head?_cons, bind_ok_iff, ok.injEq] at step
      obtain ⟨positions₁, added, rfl⟩ := step
      have ⟨mem', order'⟩ := add_current_ok isIndex.1 added
      refine ⟨⟨done ++ [p], by simp [split, tail], fun n => ?_, order' order⟩, by simp [tail]⟩
      rw [mem', mem]
      constructor
      · rintro (⟨key, held, q, member, h⟩ | ⟨key, held, h⟩)
        · exact ⟨key, held, q, by simp [member], h⟩
        · exact ⟨key, held, p, by simp, h⟩
      · rintro ⟨key, held, q, member, h⟩
        rcases List.mem_append.1 member with member | member
        · exact .inl ⟨key, held, q, member, h⟩
        · cases List.mem_singleton.1 member; exact .inr ⟨key, held, h⟩
  -- The events at these positions are copied.
  have ⟨same, there, positions'⟩ : self = log ∧ (∀ event ∈ events.val, event ∈ log.events.val) ∧ events.val.map (·.position) = positions.elements := by
    refine loop_rule copied (fun (iter', events') => ∃ done, positions.elements = done ++ iter'.elements ∧
        (∀ event ∈ events'.val, event ∈ log.events.val) ∧ events'.val.map (·.position) = done)
      (fun (self, events) => self = log ∧ (∀ event ∈ events.val, event ∈ log.events.val) ∧ events.val.map (·.position) = positions.elements)
      (fun s => s.1.elements.length) ⟨[], rfl, by simp, by simp⟩ fun (iter', events') x ⟨done, split, there, same⟩ step => ?_
    simp only [log_rs.Log.impl.current_loop1.body, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq,
      alloc.collections.btree.set.IntoIter.Insts.CoreIterTraitsIteratorIterator.next] at step
    obtain ⟨o, next, ⟨rfl, rfl⟩, step⟩ := step
    cases remaining : iter'.elements with
    | nil =>
      simp only [remaining, List.head?_nil, ok.injEq] at step; subst step
      rw [remaining, List.append_nil] at split
      exact ⟨rfl, there, by rw [same, split]⟩
    | cons n l =>
      rw [remaining] at step split
      simp only [List.head?_cons, List.tail_cons, bind_ok_iff, ok.injEq] at step
      obtain ⟨i, index, i', less, event, found, copy, cloned, events₂, pushed, rfl⟩ := step
      cases ordered_clones clones _ _ cloned
      have less := sub_ok less
      rw [show (1#usize : Std.Usize).val = 1 from rfl] at less
      obtain ⟨one, less⟩ := less
      have found := index_ok found
      -- The log contains an event at this position, and it is the last one up to it.
      have at' : event.position = n := by
        obtain ⟨key, held, _⟩ := (mem n).1 (by rw [split]; simp)
        obtain ⟨v, current⟩ := (isIndex.2 key n).1 held
        obtain ⟨other, member, position, _⟩ := mem_current_key current
        have before := (following_index_ok index sorted).1
        have last : (log.events.val.take i.val).getLast? = some event := by
          have : i'.val < log.events.val.length := (List.getElem?_eq_some_iff.1 found).1
          rw [List.getLast?_eq_getElem?, List.length_take, Nat.min_eq_left (by omega), List.getElem?_take_of_lt (by omega),
            show i.val - 1 = i'.val from less.symm, found]
        have member : other ∈ log.events.val.take i.val := by rw [before]; exact List.mem_filter.2 ⟨member, by simp [position]⟩
        have most : event.position.val ≤ n.val := by
          have := List.mem_of_getLast? last; rw [before] at this; simpa using (List.mem_filter.1 this).2
        have sorted : IsSorted (log.events.val.take i.val) := List.Pairwise.sublist (List.take_sublist ..) sorted
        obtain ⟨front, equal⟩ := List.getLast?_eq_some_iff.1 last
        rw [equal] at member sorted
        refine UScalar.eq_of_val_eq ?_
        rcases List.mem_append.1 member with member | member
        · have := (List.pairwise_append.1 sorted).2.2 other member event (by simp); omega
        · cases List.mem_singleton.1 member; exact position
      refine ⟨⟨done ++ [n], by simp [split], fun e member => ?_, ?_⟩, by simp⟩
      · rw [push_ok pushed] at member
        rcases List.mem_append.1 member with member | member
        · exact there e member
        · cases List.mem_singleton.1 member; exact List.mem_of_getElem? found
      · rw [push_ok pushed]; simp [same, at']
  subst same
  refine ⟨rfl, ?_⟩
  have equal : events.val = self.events.val.filter fun event => event.position ∈ positions.elements := by
    refine sorted_ext ?_ (List.Pairwise.filter _ sorted) fun event => ?_
    · have := order; rw [← positions'] at this; exact (List.pairwise_map (R := fun a b : key_rs.Position => a.val < b.val)).1 this
    · rw [List.mem_filter, ← positions']
      constructor
      · intro member; exact ⟨there event member, by simpa using ⟨event, member, rfl⟩⟩
      · rintro ⟨member, held⟩
        obtain ⟨other, member', same⟩ := by simpa using held
        rwa [← sorted_unique sorted (there other member') member (by rw [same])]
  simp only [equal, viewLog, List.filter_map]
  refine congrArg _ (List.filter_congr fun event member => ?_)
  simp only [Function.comp_apply, view, viewEvent]
  refine decide_eq_decide.2 ?_
  rw [mem, hasPrefix_iff, ← iter_ok started]
  constructor
  · rintro ⟨key, held, isPrefix⟩
    obtain ⟨v, current⟩ := (isIndex.2 key _).1 held
    have : event.event.key.val = key.val := by
      obtain ⟨other, member', position, same⟩ := mem_current_key current
      rwa [sorted_unique sorted member' member position] at same
    exact ⟨by simp only [Log.isCurrent, this]; rw [show Log.current (self.events.val.map (view value)) key.val = _ from current]; simp, by rw [this]; exact isPrefix⟩
  · rintro ⟨isCurrent, isPrefix⟩
    simp only [Log.isCurrent, decide_eq_true_eq, Option.map_eq_some_iff, Prod.exists, exists_eq_right] at isCurrent
    exact ⟨event.event.key, (isIndex.2 _ _).2 isCurrent, isPrefix⟩

end Locket.Code
