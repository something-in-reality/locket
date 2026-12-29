import Locket.Code.Expired

/-!
# `compact` and `compacted`
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (Ordered historyOf batchesOf upto Keeps endOf Compaction)

variable {V : Type} {value : V → Value} {clone : core.clone.Clone V} {log log' : log_rs.Log V} {process : Protocol.Process}
  {known : List Ordered}

/-- The ranges of files follow each other from `first` on, and none has its name in its range. `names` is the smallest name. -/
def Ranges (names : Nat) : Nat → List (log_rs.File V) → Nat → Prop
  | first, [], next => first = next
  | first, file :: files, next => file.first.val = first ∧ 0 < file.last.val ∧ file.last.val < names ∧ Ranges names (file.last.val + 1) files next

theorem ranges_append {names first next : Nat} {files : List (log_rs.File V)} {file : log_rs.File V} (h : Ranges names first files next)
    (start : file.first.val = next) (last : 0 < file.last.val ∧ file.last.val < names) : Ranges names first (files ++ [file]) (file.last.val + 1) := by
  induction files generalizing first with
  | nil => exact ⟨start.trans (Eq.symm h), last.1, last.2, rfl⟩
  | cons f files ih => exact ⟨h.1, h.2.1, h.2.2.1, ih h.2.2.2⟩

variable (value) in
/-- The files have the events of a compaction. Only the range of the last one contains the names. -/
structure IsCompaction (c : Compaction) (files : List (log_rs.File V)) : Prop where
  count : files.length = c.count
  ranges : ∃ before last, files = before ++ [last] ∧ Ranges c.start 1 before last.first.val ∧ last.last.val = c.last
  events : viewLog value (files.flatMap (·.events.val)) = c.log

/-- What has not expired remains. -/
theorem retain_ok {expired : alloc.collections.btree.set.BTreeSet key_rs.Position alloc.alloc.Global} {iter : alloc.vec.into_iter.IntoIter (log_rs.Ordered V)}
    {v v' : alloc.vec.Vec (log_rs.Ordered V)} (h : log_rs.Log.compact_loop0 iter v expired = ok v') :
    v'.val = v.val ++ (alloc.vec.Vec.val iter).filter (·.position ∉ expired.elements) := by
  refine loop_rule h (fun (iter', v') => v'.val ++ (alloc.vec.Vec.val iter').filter (·.position ∉ expired.elements) =
      v.val ++ (alloc.vec.Vec.val iter).filter (·.position ∉ expired.elements)) (fun v' => v'.val = v.val ++ (alloc.vec.Vec.val iter).filter (·.position ∉ expired.elements))
    (fun s => (alloc.vec.Vec.val s.1).length) rfl fun (iter', v₁) x same step => ?_
  simp only [log_rs.Log.compact_loop0.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_owned_ok called
  cases remaining : alloc.vec.Vec.val iter' with
  | nil =>
    rw [remaining] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    subst step
    simpa [remaining] using same
  | cons event l =>
    rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff] at step
    obtain ⟨b, contained, step⟩ := step
    have contained := set_contains_ok position_orders (fun _ => rfl) contained
    dsimp only at same
    rw [remaining] at same
    split at step
    · rename_i gone
      simp only [ok.injEq] at step
      subst step
      refine ⟨?_, by simp [tail]⟩
      rw [List.filter_cons_of_neg (by simpa using contained.1 gone)] at same
      simpa [tail] using same
    · rename_i stays
      simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨v₂, pushed, rfl⟩ := step
      refine ⟨?_, by simp [tail]⟩
      rw [List.filter_cons_of_pos (by simpa using mt contained.2 stays)] at same
      simpa [tail, push_ok pushed] using same

theorem part_pos {r : Std.Usize} (h : log_rs.PART = ok r) : 0 < r.val := by
  simp only [log_rs.PART, HShiftLeft.hShiftLeft, UScalar.shiftLeft_IScalar, UScalar.shiftLeft] at h
  split at h
  · split at h
    · simp only [ok.injEq] at h
      subst h
      change 0 < (BitVec.shiftLeft (64#usize : Std.Usize).bv 20).toNat
      rcases System.Platform.numBits_eq with bits | bits
      all_goals
        have value : (64#usize : Std.Usize).bv.toNat = 64 := rfl
        have width : UScalarTy.Usize.numBits = System.Platform.numBits := rfl
        rw [BitVec.shiftLeft_eq, BitVec.toNat_shiftLeft, value, width, bits]; decide
    · simp at h
  · simp at h

set_option linter.unusedSimpArgs false in
/-- The events up to `last` are divided into files with consecutive names and ranges. -/
theorem divide_ok (clones : Clones clone) {iter : core.slice.iter.Iter (log_rs.Ordered V)} {start last₀ «end» first₀ : key_rs.Position} {names : Nat}
    (positive : ∀ event ∈ rest iter, event.position.val ≤ «end».val → 0 < event.position.val ∧ event.position.val < names) (less : start.val ≤ «end».val)
    (one : first₀.val = 1) {name' files events first}
    (h : log_rs.Log.compact_loop1 clone iter start «end» (alloc.vec.Vec.new _) last₀ 0#usize (alloc.vec.Vec.new _) first₀ = ok (name', files, events, first)) :
    files.val.map (·.1.val) = List.range' start.val files.val.length ∧ name'.val = start.val + files.val.length ∧ name'.val ≤ «end».val ∧
      Ranges names 1 (files.val.map (·.2)) first.val ∧
      files.val.flatMap (·.2.events.val) ++ events.val = (rest iter).filter (·.position.val ≤ «end».val) := by
  refine loop_rule h (fun (iter', name', files, last, size, events, first) => ∃ done, rest iter = done ++ rest iter' ∧
      files.val.map (·.1.val) = List.range' start.val files.val.length ∧ name'.val = start.val + files.val.length ∧ name'.val ≤ «end».val ∧
      Ranges names 1 (files.val.map (·.2)) first.val ∧ (0 < size.val → 0 < last.val ∧ last.val < names) ∧
      files.val.flatMap (·.2.events.val) ++ events.val = done.filter (·.position.val ≤ «end».val))
    (fun (name', files, events, first) => files.val.map (·.1.val) = List.range' start.val files.val.length ∧ name'.val = start.val + files.val.length ∧ name'.val ≤ «end».val ∧
      Ranges names 1 (files.val.map (·.2)) first.val ∧
      files.val.flatMap (·.2.events.val) ++ events.val = (rest iter).filter (·.position.val ≤ «end».val))
    (fun s => (rest s.1).length) ⟨[], rfl, by simp, by simp, less, one.symm, by simp, by simp⟩ ?_
  rintro ⟨iter', name', files, last, size, events, first⟩ x ⟨done, split, all, place, inside, ranges, sizes, same⟩ step
  simp only [log_rs.Log.compact_loop1.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_ok called
  cases remaining : rest iter' with
  | nil =>
    rw [remaining] at head split; subst head
    simp only [List.head?_nil, ok.injEq] at step
    subst step
    rw [split, List.append_nil]
    exact ⟨all, place, inside, ranges, same⟩
  | cons event l =>
    rw [remaining] at head tail split; subst head
    simp only [List.head?_cons, bind_ok_iff] at step
    obtain ⟨b, compared, step⟩ := step
    have compared := position_compares.2.1 compared
    split at step
    · rename_i kept
      rw [compared] at kept
      have kept : event.position.val ≤ «end».val := by simpa using kept
      have bounds := positive event (by rw [split]; simp) kept
      simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
      obtain ⟨part, h₁, name₁, files₁, size₁, events₁, first₁, iter₁, full, size₂, added, event', cloned, events₂, pushed, step⟩ := step
      simp only [ok.injEq] at step
      subst step
      cases ordered_clones clones _ _ cloned
      have full : iter₁ = next ∧ files₁.val.map (·.1.val) = List.range' start.val files₁.val.length ∧ name₁.val = start.val + files₁.val.length ∧
          name₁.val ≤ «end».val ∧ Ranges names 1 (files₁.val.map (·.2)) first₁.val ∧
          files₁.val.flatMap (·.2.events.val) ++ events₁.val = files.val.flatMap (·.2.events.val) ++ events.val := by
        split at full
        · rename_i large
          have large : part.val ≤ size.val := by simpa using large
          have := part_pos h₁
          simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair] at full
          obtain ⟨b, compared, full⟩ := full
          have compared := position_compares.1 compared
          split at full
          · rename_i free
            rw [compared] at free
            have free : name'.val < «end».val := by simpa using free
            simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq] at full
            obtain ⟨_, _, _, _, _, ⟨files₂, pushed', name₂, next₁, first₂, next₂, rfl, rfl, rfl, rfl, rfl⟩, rfl, rfl, rfl, rfl, rfl, rfl⟩ := full
            have next₁ := next_position_ok next₁; have next₂ := next_position_ok next₂; have pushed' := push_ok pushed'
            refine ⟨rfl, ?_, ?_, by omega, ?_, ?_⟩
            · rw [pushed', List.map_append, all, List.length_append, List.length_singleton, ← List.range'_append_1]; simp [place]
            · rw [pushed', List.length_append, List.length_singleton]; omega
            · rw [pushed', List.map_append, next₂]; exact ranges_append ranges rfl (sizes (by omega))
            · simp [pushed']
          · simp only [ok.injEq, Prod.mk.injEq] at full
            obtain ⟨_, _, _, _, _, ⟨rfl, rfl, rfl, rfl, rfl⟩, rfl, rfl, rfl, rfl, rfl, rfl⟩ := full
            exact ⟨rfl, all, place, inside, ranges, rfl⟩
        · simp only [ok.injEq, Prod.mk.injEq] at full
          obtain ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩ := full
          exact ⟨rfl, all, place, inside, ranges, rfl⟩
      obtain ⟨rfl, all, place, inside, ranges, same'⟩ := full
      refine ⟨⟨done ++ [event], by simp [split, tail], all, place, inside, ranges, fun _ => bounds, ?_⟩, by simp [tail]⟩
      rw [push_ok pushed, ← List.append_assoc, same', same]; simp [kept]
    · rename_i later
      rw [compared] at later
      have later : ¬ event.position.val ≤ «end».val := by simpa using later
      simp only [ok.injEq] at step
      subst step
      exact ⟨⟨done ++ [event], by simp [split, tail], all, place, inside, ranges, sizes, by rw [same]; simp [later]⟩, by simp [tail]⟩

theorem is_durable_ok {position : key_rs.Position} (h : log_rs.Log.is_durable clone log position = ok true) :
    log.is_replaced = false ∧ position.val ≤ log.durable.val := by
  simp only [log_rs.Log.is_durable] at h
  split at h
  · simp at h
  · rename_i open_
    exact ⟨by simpa using open_, by simpa using (position_compares.2.1 h).symm⟩

theorem insert_names_ok {iter : core.slice.iter.Iter (key_rs.Position × log_rs.File V)} {set set'} {size size' : Std.Usize}
    (h : log_rs.Log.compact_loop2 iter set size = ok (set', size')) :
    ∀ n ∈ set'.elements, n ∈ set.elements ∨ ∃ file ∈ rest iter, file.1 = n := by
  refine loop_rule h (fun (iter', set₁, _) => (∀ file ∈ rest iter', file ∈ rest iter) ∧
      ∀ n ∈ set₁.elements, n ∈ set.elements ∨ ∃ file ∈ rest iter, file.1 = n)
    (fun (set', _) => ∀ n ∈ set'.elements, n ∈ set.elements ∨ ∃ file ∈ rest iter, file.1 = n)
    (fun s => (rest s.1).length) ⟨fun _ h => h, fun _ h => .inl h⟩ fun (iter', set₁, size₁) x ⟨sub, names⟩ step => ?_
  simp only [log_rs.Log.compact_loop2.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_ok called
  cases remaining : rest iter' with
  | nil =>
    rw [remaining] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    subst step; exact names
  | cons file l =>
    obtain ⟨name', file⟩ := file
    rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
    obtain ⟨_, set₂, inserted, _, _, _, _, step⟩ := step
    subst step
    have ⟨mem, _⟩ := set_insert_ok position_orders inserted
    refine ⟨⟨fun f member => sub f (by rw [remaining]; rw [tail] at member; exact List.mem_cons_of_mem _ member), fun n member => ?_⟩, by simp [tail]⟩
    rcases (mem n).1 member with rfl | member
    · exact .inr ⟨(n, file), sub _ (by simp [remaining]), rfl⟩
    · exact names n member

theorem filter_split {events : List (log_rs.Ordered V)} (sorted : IsSorted events) (position : Nat) :
    events = events.filter (·.position.val ≤ position) ++ events.filter (position < ·.position.val) := by
  have ⟨take, drop⟩ := takeWhile_eq_filter sorted position
  conv => lhs; rw [← List.take_append_drop (events.takeWhile (·.position.val ≤ position)).length events]
  rw [drop, ← List.prefix_iff_eq_take.1 (List.takeWhile_prefix _), take]

theorem viewLog_filter {events : List (log_rs.Ordered V)} (p : Nat → Bool) :
    viewLog value (events.filter (p ·.position.val)) = (viewLog value events).filter (p ·.2) := by
  simp [viewLog, List.filter_map, Function.comp_def, view]

theorem compact_ok (clones : Clones clone) {files : alloc.vec.Vec (key_rs.Position × log_rs.File V)}
    (rep : Represents value known log process) (sorted : process.events.Sorted) (positive : ∀ event ∈ process.events, 0 < event.2)
    (pending : ∀ event ∈ (historyOf process.pending).log, process.durable < event.2)
    (gap : ∀ start last, process.reserved = some (start, last) → start < last ∧ ∀ event ∈ process.events, event.2 ≤ start ∨ last < event.2)
    (h : log_rs.Log.compact clone log = ok (some files, log')) :
    ∃ (c : Compaction) (start : Nat), process.reserved = some (start, c.last) ∧ c.start = start + 1 ∧ c.last ≤ process.durable ∧ 0 < c.count ∧ c.start + c.count ≤ c.last + 1 ∧
      Keeps (upto c.last process.log) c.log ∧ files.val.map (·.1.val) = List.range' c.start c.count ∧
      IsCompaction value c (files.val.map (·.2)) ∧ (∀ file ∈ files.val, ∀ event ∈ file.2.events.val, event ∈ log.events.val) ∧
      Represents value known log' (process.compact c) ∧ log'.is_replaced = log.is_replaced ∧ log'.compaction = log.compaction := by
  have sorted' := rep.sorted sorted
  simp only [log_rs.Log.compact, bind_ok_iff] at h
  obtain ⟨flow, branch, h⟩ := h
  cases reservation : log.compaction with
  | none =>
    simp only [reservation, core.option.Option.Insts.CoreOpsTry_traitTry.branch, ok.injEq] at branch
    subst branch
    simp only [bind_ok_iff, core.option.Option.Insts.CoreOpsTry_traitFromResidualOptionNever.from_residual, ok.injEq, exists_eq_left', Prod.mk.injEq] at h
    cases h.1
  | some reservation' =>
    obtain ⟨start, «end», time⟩ := reservation'
    simp only [reservation, core.option.Option.Insts.CoreOpsTry_traitTry.branch, ok.injEq] at branch
    subst branch
    simp only [bind_ok_iff, uncurry_apply_pair] at h
    obtain ⟨b, isDurable, h⟩ := h
    split at h
    · rename_i yes; subst yes
      have ⟨_, isDurable⟩ := is_durable_ok isDurable
      rw [rep.durable] at isDurable
      simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq, Option.some.injEq, core.mem.take,
        alloc.vec.Vec.Insts.CoreDefaultDefault.default, alloc.vec.IntoIteratorVec.into_iter, key_rs.Position.Insts.CoreDefaultDefault.default] at h
      obtain ⟨expired, expires, v, v₁, ⟨_, rfl, rfl, rfl⟩, _, whole, kept, retained, last, rfl, first, one, iter, started, name', files₁, events, first₁, divided,
        files₂, pushed, iter₂, started₂, names, size, inserted, rfl, rfl⟩ := h
      cases Result.ok_injective whole
      have ⟨inside, keeps⟩ := expired_ok (value := value) (log := { log with compacted_to := «end» }) sorted' expires
      have retained := retain_ok retained
      replace retained : kept.val = log.events.val.filter (·.position ∉ expired.elements) := by rw [retained]; simp
      have sortedK : IsSorted kept.val := by rw [retained]; exact List.Pairwise.filter _ sorted'
      obtain ⟨start', reserved, starts⟩ : ∃ start', process.reserved = some (start', «end».val) ∧ start.val = start' + 1 := by
        have same := rep.reserved
        rw [reservation] at same
        cases other : process.reserved with
        | none => simp [other] at same
        | some r => simp [other] at same; exact ⟨r.1, by rw [same.2], same.1⟩
      have ⟨wide, gap⟩ := gap start' _ reserved
      have mem : ∀ event ∈ kept.val, event ∈ log.events.val := fun event member => by rw [retained] at member; exact (List.mem_filter.1 member).1
      have inProcess : ∀ event ∈ log.events.val, view value event ∈ process.events := fun event member => by
        rw [← rep.events]; exact List.mem_map_of_mem member
      have ⟨all, place, room, ranges, same⟩ := divide_ok clones (names := start.val)
        (fun event member less => by
          rw [iter_vec_ok started] at member
          have member := inProcess event (mem event member)
          have := gap _ member; have := positive _ member
          simp only [view] at *; omega) (by omega) (next_position_ok one) divided
      rw [iter_vec_ok started] at same
      have pushed := push_ok pushed
      let c : Compaction := ⟨start.val, «end».val, files₂.val.length, viewLog value (kept.val.filter (·.position.val ≤ «end».val))⟩
      -- What is after the end of the compaction has not expired.
      have later : ∀ position, «end».val ≤ position → kept.val.filter (position < ·.position.val) = log.events.val.filter (position < ·.position.val) := by
        intro position less
        rw [retained, List.filter_filter]
        refine List.filter_congr fun event _ => ?_
        by_cases after : position < event.position.val
        · have : event.position ∉ expired.elements := fun member => by have := inside _ member; omega
          simp [after, this]
        · simp [after]
      have log' : viewLog value kept.val = c.log ++ process.log.filter («end».val < ·.2) ++ (historyOf process.pending).log := by
        conv => lhs; rw [filter_split sortedK «end».val]
        rw [viewLog, List.map_append, List.append_assoc]
        refine congrArg₂ _ rfl ?_
        rw [later _ (Nat.le_refl _)]
        have := viewLog_filter (value := value) (events := log.events.val) (fun position => decide («end».val < position))
        refine this.trans ?_
        rw [rep.events, Protocol.Process.events, List.filter_append]
        refine congrArg₂ _ rfl (List.filter_eq_self.2 fun event member => ?_)
        have := pending event member; simp; omega
      have upto_ : upto «end».val process.log = viewLog value (log.events.val.filter (·.position.val ≤ «end».val)) := by
        have := viewLog_filter (value := value) (events := log.events.val) (fun position => decide (position ≤ «end».val))
        have none_ : (historyOf process.pending).log.filter (fun event => decide (event.2 ≤ «end».val)) = [] :=
          List.filter_eq_nil_iff.2 fun event member => by have := pending event member; simp; omega
        refine Eq.trans ?_ this.symm
        rw [rep.events, Protocol.Process.events, List.filter_append, none_, List.append_nil]; rfl
      have keeps' : Keeps (upto c.last process.log) c.log := by
        change Keeps (upto «end».val process.log) (viewLog value (kept.val.filter (·.position.val ≤ «end».val)))
        rw [upto_, retained, List.filter_filter]
        rw [List.filter_filter] at keeps
        simpa only [Bool.and_comm] using keeps
      have current : (process.compact c).events.current = process.events.current := by
        change Log.current (c.log ++ process.log.filter («end».val < ·.2) ++ (historyOf process.pending).log) = _
        have logs : process.log.Sorted := Protocol.sorted_sublist (List.sublist_append_left ..) sorted
        have whole : Keeps process.log (c.log ++ process.log.filter («end».val < ·.2)) := by
          conv => arg 1; rw [Protocol.split_at logs «end».val]
          exact Protocol.keeps_append keeps' _
        exact Protocol.keeps_current (Protocol.keeps_append whole _)
      refine ⟨c, start', reserved, starts, isDurable, by simp [c, pushed], ?_, keeps', ?_, ⟨by simp [c], ?_, ?_⟩, fun file held event member => ?_, ?_, rfl, reservation⟩
      · simp only [c, pushed, List.length_append, List.length_singleton]; omega
      · simp only [c, pushed, List.map_append, all, List.length_append, List.length_singleton]
        rw [← List.range'_append_1]; simp [place]
      · refine ⟨files₁.val.map (·.2), _, by rw [pushed, List.map_append]; rfl, ranges, rfl⟩
      · simp only [c, pushed, List.map_append, List.flatMap_append, List.flatMap_map]
        rw [← same]; simp
      · refine mem event ?_
        have : event ∈ kept.val.filter (·.position.val ≤ «end».val) := by
          rw [← same]
          rw [pushed] at held
          rcases List.mem_append.1 held with held | held
          · exact List.mem_append_left _ (List.mem_flatMap.2 ⟨file, held, member⟩)
          · cases List.mem_singleton.1 held; exact List.mem_append_right _ member
        exact (List.mem_filter.1 this).1
      · constructor
        · exact log'
        · change (kept.val.filter (process.durable < ·.position.val)).map (tag value) = _
          rw [later _ isDurable]; exact rep.pending
        · exact fun event member => rep.known event (mem event member)
        · exact ⟨rep.current.1, fun key position => by rw [current]; exact rep.current.2 key position⟩
        · exact rep.position
        · exact rep.last
        · exact rep.durable
        · rfl
        · intro n member
          change n.val ∈ (List.range c.count).map (c.start + ·) ++ process.names
          rcases insert_names_ok inserted n member with old | ⟨file, held, rfl⟩
          · exact List.mem_append_right _ (rep.names n old)
          · refine List.mem_append_left _ ?_
            rw [iter_vec_ok started₂] at held
            have : file.1.val ∈ files₂.val.map (·.1.val) := List.mem_map_of_mem held
            simp only [pushed, List.map_append, all, List.map_cons, List.map_nil, place, List.mem_append, List.mem_range'_1, List.mem_singleton] at this
            simp only [c, pushed, List.length_append, List.length_singleton, List.mem_map, List.mem_range]
            exact ⟨file.1.val - start.val, by omega, by omega⟩
        · exact rep.write
        · exact rep.reserved
        · change log.pending.val = bytes (kept.val.filter (process.durable < ·.position.val))
          rw [later _ isDurable]; exact rep.unwritten
        · intro last size write
          change size.val = bytes (kept.val.filter fun event => process.durable < event.position.val ∧ event.position.val ≤ last.val)
          have narrow : ∀ events : List (log_rs.Ordered V), events.filter (fun event => decide (process.durable < event.position.val ∧ event.position.val ≤ last.val)) =
              (events.filter (process.durable < ·.position.val)).filter (·.position.val ≤ last.val) := fun events => by
            rw [List.filter_filter]; refine List.filter_congr fun event _ => ?_; simp [and_comm]
          rw [narrow, later _ isDurable, ← narrow]; exact rep.written _ _ write
    · simp at h

theorem compact_none (h : log_rs.Log.compact clone log = ok (none, log')) : log' = log := by
  simp only [log_rs.Log.compact, bind_ok_iff] at h
  obtain ⟨flow, branch, h⟩ := h
  cases reservation : log.compaction with
  | none =>
    simp only [reservation, core.option.Option.Insts.CoreOpsTry_traitTry.branch, ok.injEq] at branch
    subst branch
    simp only [bind_ok_iff, core.option.Option.Insts.CoreOpsTry_traitFromResidualOptionNever.from_residual, ok.injEq, exists_eq_left', Prod.mk.injEq] at h
    exact h.2.symm
  | some r =>
    obtain ⟨start, «end», time⟩ := r
    simp only [reservation, core.option.Option.Insts.CoreOpsTry_traitTry.branch, ok.injEq] at branch
    subst branch
    simp only [bind_ok_iff, uncurry_apply_pair] at h
    obtain ⟨b, _, h⟩ := h
    split at h
    · simp [bind_ok_iff] at h
    · simpa [eq_comm] using h

theorem split_names_ok {iter : alloc.collections.btree.set.IntoIter key_rs.Position alloc.alloc.Global} {kept gone kept' gone'} {start : key_rs.Position}
    (h : log_rs.Log.impl.compacted_loop1 iter kept gone start = ok (kept', gone')) :
    (∀ n ∈ kept'.elements, n ∈ kept.elements ∨ n ∈ iter.elements ∧ start.val ≤ n.val) ∧
      ∀ n ∈ gone'.elements, n ∈ gone.elements ∨ n ∈ iter.elements ∧ n.val < start.val := by
  refine loop_rule h (fun (iter', kept', gone') => (∀ n ∈ iter'.elements, n ∈ iter.elements) ∧
      (∀ n ∈ kept'.elements, n ∈ kept.elements ∨ n ∈ iter.elements ∧ start.val ≤ n.val) ∧
      ∀ n ∈ gone'.elements, n ∈ gone.elements ∨ n ∈ iter.elements ∧ n.val < start.val)
    (fun (kept', gone') => (∀ n ∈ kept'.elements, n ∈ kept.elements ∨ n ∈ iter.elements ∧ start.val ≤ n.val) ∧
      ∀ n ∈ gone'.elements, n ∈ gone.elements ∨ n ∈ iter.elements ∧ n.val < start.val)
    (fun s => s.1.elements.length) ⟨fun _ h => h, fun _ h => .inl h, fun _ h => .inl h⟩ fun (iter', kept₁, gone₁) x ⟨sub, keep, delete⟩ step => ?_
  simp only [log_rs.Log.impl.compacted_loop1.body, alloc.collections.btree.set.IntoIter.Insts.CoreIterTraitsIteratorIterator.next, bind_ok_iff, Prod.exists,
    uncurry_apply_pair, ok.injEq, Prod.mk.injEq] at step
  obtain ⟨o, next, ⟨rfl, rfl⟩, step⟩ := step
  cases remaining : iter'.elements with
  | nil =>
    simp only [remaining, List.head?_nil, ok.injEq] at step
    subst step; exact ⟨keep, delete⟩
  | cons n l =>
    simp only [remaining, List.head?_cons, List.tail_cons, bind_ok_iff] at step
    obtain ⟨b, compared, step⟩ := step
    have compared := position_compares.1 compared
    have there := sub n (by simp [remaining])
    have sub : ∀ n ∈ l, n ∈ iter.elements := fun n member => sub n (by simp [remaining, member])
    split at step
    · rename_i less
      rw [compared] at less
      simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
      obtain ⟨_, set, inserted, rfl⟩ := step
      have ⟨mem, _⟩ := set_insert_ok position_orders inserted
      refine ⟨⟨sub, keep, fun m member => ?_⟩, by simp⟩
      rcases (mem m).1 member with rfl | member
      · exact .inr ⟨there, by simpa using less⟩
      · exact delete m member
    · rename_i less
      rw [compared] at less
      simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at step
      obtain ⟨_, set, inserted, rfl⟩ := step
      have ⟨mem, _⟩ := set_insert_ok position_orders inserted
      refine ⟨⟨sub, fun m member => ?_, delete⟩, by simp⟩
      rcases (mem m).1 member with rfl | member
      · exact .inr ⟨there, by simpa using less⟩
      · exact keep m member

/-- `compacted` returns names before the compaction, and forgets them. -/
theorem compacted_ok (rep : Represents value known log process) {start : Nat} {c : Compaction} (reserved : process.reserved = some (start, c.last))
    (starts : c.start = start + 1) {now : Std.U64} {names blobs} (h : log_rs.Log.impl.compacted clone log now = ok ((names, blobs), log')) :
    (∀ n ∈ names.elements, n.val ∈ process.names.filter (· < c.start)) ∧ log'.is_replaced = log.is_replaced ∧
      Represents value known log' { process with reserved := none, running := none, names := process.names.filter (c.start ≤ ·) } := by
  have same := rep.reserved
  simp only [log_rs.Log.impl.compacted, bind_ok_iff, alloc.collections.btree.set.BTreeSetTGlobal.new, ok.injEq, exists_eq_left', core.option.Option.take] at h
  cases reservation : log.compaction with
  | none => simp [reservation, reserved] at same
  | some r =>
    obtain ⟨first, last, time⟩ := r
    rw [reservation, reserved] at same
    have equal : first.val = c.start := by have := (Prod.mk.inj (Option.some.inj same)).1; omega
    rw [reservation] at h
    simp only [uncurry_apply_pair, bind_ok_iff, Prod.exists, ok.injEq, Prod.mk.injEq, core.mem.take,
      alloc.collections.btree.set.BTreeSetTGlobal.Insts.CoreDefaultDefault.default,
      alloc.collections.btree.set.BTreeSet.Insts.CoreIterTraitsCollectIntoIteratorTIntoIter.into_iter] at h
    obtain ⟨_, _, ⟨_, rfl, rfl, rfl⟩, _, rfl, kept, gone, split, _, _, _, _, _, _, ⟨rfl, rfl⟩, rfl⟩ := h
    have ⟨keep, delete⟩ := split_names_ok split
    refine ⟨fun n member => ?_, rfl, ?_⟩
    · have ⟨held, less⟩ := (delete n member).resolve_left (by simp)
      exact List.mem_filter.2 ⟨rep.names n held, by simp; omega⟩
    · exact { rep with
        names := fun n member => by
          have ⟨held, less⟩ := (keep n member).resolve_left (by simp)
          exact List.mem_filter.2 ⟨rep.names n held, by simp; omega⟩
        reserved := rfl }

end Locket.Code
