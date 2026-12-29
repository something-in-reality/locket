import Locket.Code.Compact
import Locket.Code.Poll

/-!
# `next` and `open`

A process that opens the log reads the last complete compaction and the writes after it.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (Ordered File Files Follows historyOf batchesOf Compaction)

variable {V : Type} {value : V → Value} {files : List (key_rs.Position × log_rs.File V)} {files' : Files}
  {layout : Compaction → List (key_rs.Position × log_rs.File V)}

variable (value) in
/-- The files in the storage are those of the protocol. `layout` has the files of each compaction. -/
structure Stores (layout : Compaction → List (key_rs.Position × log_rs.File V)) (files : List (key_rs.Position × log_rs.File V)) (files' : Files) : Prop where
  unique : ∀ a ∈ files, ∀ b ∈ files, a.1 = b.1 → a = b
  file : ∀ file ∈ files, (∃ w ∈ files'.writes, file.1 = file.2.first ∧ IsFile value file.2 w) ∨
    ∃ part ∈ files'.parts, (layout part.1)[part.2]? = some file
  write : ∀ w ∈ files'.writes, ∃ file ∈ files, file.1 = file.2.first ∧ IsFile value file.2 w
  part : ∀ part ∈ files'.parts, ∃ file ∈ files, (layout part.1)[part.2]? = some file

variable (value) in
/-- The files of a compaction, with their names. -/
structure IsLayout (c : Compaction) (files : List (key_rs.Position × log_rs.File V)) : Prop where
  names : files.map (·.1.val) = List.range' c.start c.count
  isCompaction : IsCompaction value c (files.map (·.2))
  start : 1 < c.start
  count : 0 < c.count ∧ c.start + c.count ≤ c.last + 1

variable (value) in
/-- What the storage of the protocol contains. -/
structure Separate (layout : Compaction → List (key_rs.Position × log_rs.File V)) (files' : Files) : Prop where
  isLayout : ∀ part ∈ files'.parts, IsLayout value part.1 (layout part.1)
  named : ∀ part ∈ files'.parts, ∀ w ∈ files'.writes, ¬ (part.1.start ≤ w.first ∧ w.first ≤ part.1.last)
  apart : ∀ a ∈ files'.parts, ∀ b ∈ files'.parts, a.1.start ≤ b.1.last → b.1.start ≤ a.1.last → a.1 = b.1
  positive : ∀ w ∈ files'.writes, 0 < w.first

theorem position_ne_ok {a b : key_rs.Position} {result : Bool}
    (h : core.cmp.PartialEq.ne.trait_default key_rs.Position.Insts.CoreCmpPartialEqPosition a b = ok result) : result = decide (a.val ≠ b.val) := by
  simp only [core.cmp.PartialEq.ne.trait_default, core.cmp.PartialEq.ne.default, bind_tc_eq, bind_ok_iff, ok.injEq] at h
  obtain ⟨same, compared, rfl⟩ := h
  rw [position_eq_ok compared]; simp

/-! ## The files of a compaction -/

theorem ranges_get {names first next : Nat} {files : List (log_rs.File V)} (h : Ranges names first files next) :
    (∀ i file, files[i]? = some file → 0 < file.last.val ∧ file.last.val < names ∧ (i = 0 → file.first.val = first) ∧
      ∀ j before, i = j + 1 → files[j]? = some before → file.first.val = before.last.val + 1) ∧
    (files = [] → next = first) ∧ ∀ last, files.getLast? = some last → next = last.last.val + 1 := by
  induction files generalizing first with
  | nil => exact ⟨by simp, fun _ => Eq.symm h, by simp⟩
  | cons f files ih =>
    obtain ⟨start, positive, less, rest⟩ := h
    have ⟨get, empty, last⟩ := ih rest
    refine ⟨fun i file there => ?_, by simp, fun last' there => ?_⟩
    · cases i with
      | zero => simp at there; subst there; exact ⟨positive, less, fun _ => start, by omega⟩
      | succ i =>
        simp at there
        have ⟨a, b, c, d⟩ := get i file there
        refine ⟨a, b, by omega, fun j before equal there' => ?_⟩
        cases equal
        cases i with
        | zero => simp at there'; subst there'; exact c rfl
        | succ i => simp at there'; exact d i before rfl there'
    · cases files with
      | nil => simp at there; subst there; exact empty rfl
      | cons g files => rw [List.getLast?_cons_cons] at there; exact last last' there

theorem IsLayout.length {c : Compaction} {files : List (key_rs.Position × log_rs.File V)} (h : IsLayout value c files) : files.length = c.count := by
  simpa using congrArg List.length h.names

theorem IsLayout.get {c : Compaction} {files : List (key_rs.Position × log_rs.File V)} (h : IsLayout value c files) {i : Nat} {file}
    (there : files[i]? = some file) : i < c.count ∧ file.1.val = c.start + i ∧ (i = 0 → file.2.first.val = 1) ∧
      (∀ j before, i = j + 1 → files[j]? = some before → file.2.first.val = before.2.last.val + 1 ∧ 0 < before.2.last.val) ∧
      (i + 1 < c.count → file.2.last.val < c.start) ∧ (i + 1 = c.count → file.2.last.val = c.last) ∧ file.2.first.val < file.1.val := by
  have length := h.length
  obtain ⟨before, last, equal, ranges, final⟩ := h.isCompaction.ranges
  have ⟨get, empty, next⟩ := ranges_get ranges
  have size : before.length + 1 = c.count := by have := congrArg List.length equal; simp at this; omega
  have less : i < files.length := (List.getElem?_eq_some_iff.1 there).1
  have named : file.1.val = c.start + i := by
    have := congrArg (·[i]?) h.names
    simp only [List.getElem?_map, there, Option.map_some, List.getElem?_range' (show i < c.count by omega)] at this
    simpa using this
  have there' : (before ++ [last])[i]? = some file.2 := by rw [← equal, List.getElem?_map, there]; rfl
  have start := h.start
  have first : (i = 0 → file.2.first.val = 1) ∧
      ∀ j g, i = j + 1 → files[j]? = some g → file.2.first.val = g.2.last.val + 1 ∧ 0 < g.2.last.val ∧ g.2.last.val < c.start := by
    have earlier : ∀ j g, j < before.length → files[j]? = some g → before[j]? = some g.2 := fun j g small held => by
      have : (before ++ [last])[j]? = some g.2 := by rw [← equal, List.getElem?_map, held]; rfl
      rwa [List.getElem?_append_left small] at this
    by_cases small : i < before.length
    · rw [List.getElem?_append_left small] at there'
      have ⟨_, _, zero, more⟩ := get i _ there'
      refine ⟨zero, fun j g same held => ?_⟩
      have held := earlier j g (by omega) held
      exact ⟨more j _ same held, (get j _ held).1, (get j _ held).2.1⟩
    · have : i = before.length := by omega
      subst this
      simp at there'; subst there'
      refine ⟨fun zero => empty (List.eq_nil_of_length_eq_zero zero), fun j g same held => ?_⟩
      have held := earlier j g (by omega) held
      exact ⟨next _ (by rw [List.getLast?_eq_getElem?, same]; simpa using held), (get j _ held).1, (get j _ held).2.1⟩
  refine ⟨by omega, named, first.1, fun j g same held => ⟨(first.2 j g same held).1, (first.2 j g same held).2.1⟩, fun more => ?_, fun final' => ?_, ?_⟩
  · rw [List.getElem?_append_left (by omega)] at there'; exact (get i _ there').2.1
  · have : i = before.length := by omega
    subst this
    simp at there'; subst there'; exact final
  · rcases Nat.eq_zero_or_pos i with zero | some
    · have := first.1 zero; omega
    · obtain ⟨j, rfl⟩ : ∃ j, i = j + 1 := ⟨i - 1, by omega⟩
      have := first.2 j _ rfl (List.getElem?_eq_getElem (show j < files.length by omega)); omega

/-- A file whose name is in the range of a compaction is one of its files. -/
theorem Stores.inside (stores : Stores value layout files files') (separate : Separate value layout files') {part : Compaction × Nat}
    (member : part ∈ files'.parts) {file} (there : file ∈ files) (left : part.1.start ≤ file.1.val) (right : file.1.val ≤ part.1.last) :
    ∃ i : Nat, (layout part.1)[i]? = some file := by
  rcases stores.file file there with ⟨w, held, named, isFile⟩ | ⟨other, held, found⟩
  · have := separate.named part member w held
    rw [named, isFile.first] at left right; exact absurd ⟨left, right⟩ this
  · have get := (separate.isLayout other held).get found
    have := (separate.isLayout other held).count
    have := separate.apart part member other held (by omega) (by omega)
    exact ⟨_, this ▸ found⟩

/-- A file of a compaction begins before its name. -/
theorem Stores.earlier (stores : Stores value layout files files') (separate : Separate value layout files') {file} (there : file ∈ files) :
    (file.2.first.val < file.1.val ∧ ∃ part ∈ files'.parts, (layout part.1)[part.2]? = some file) ∨
      file.1 = file.2.first ∧ ∃ w ∈ files'.writes, IsFile value file.2 w := by
  rcases stores.file file there with ⟨w, held, named, isFile⟩ | ⟨other, held, found⟩
  · exact .inr ⟨named, w, held, isFile⟩
  · exact .inl ⟨((separate.isLayout other held).get found).2.2.2.2.2.2, other, held, found⟩

/-- Whether every file of a compaction is there. -/
def IsComplete (files' : Files) (c : Compaction) : Prop := 0 < c.count ∧ ∀ index < c.count, (c, index) ∈ files'.parts

theorem compaction_end_ok (stores : Stores value layout files files') (separate : Separate value layout files')
    {map : alloc.collections.btree.map.BTreeMap key_rs.Position (log_rs.File V) alloc.alloc.Global} (entries : map.entries = files)
    (ascending : files.Pairwise (·.1.val < ·.1.val)) {part : Compaction × Nat} (member : part ∈ files'.parts) {n : key_rs.Position}
    (start : n.val = part.1.start) {result} (h : log_rs.compaction_end map n = ok result) :
    (∀ last, result = some last → IsComplete files' part.1 ∧ last.val + 1 = part.1.start + part.1.count) ∧
      (result = none → ¬ IsComplete files' part.1) := by
  have isLayout := separate.isLayout part member
  obtain ⟨positive, room⟩ := isLayout.count
  have length := isLayout.length
  simp only [log_rs.compaction_end, bind_ok_iff, key_rs.Position.Insts.CoreDefaultDefault.default, ok.injEq, exists_eq_left'] at h
  obtain ⟨first, one, h⟩ := h
  have one := next_position_ok one
  -- The files before the name `n` are there.
  refine loop_rule h (fun (n, first) => ∃ i < part.1.count, n.val = part.1.start + i ∧ (∀ j < i, (part.1, j) ∈ files'.parts) ∧
      ((i = 0 → first.val = 1) ∧ ∀ j before, i = j + 1 → (layout part.1)[j]? = some before → first.val = before.2.last.val + 1))
    (fun result => (∀ last, result = some last → IsComplete files' part.1 ∧ last.val + 1 = part.1.start + part.1.count) ∧
      (result = none → ¬ IsComplete files' part.1))
    (fun s => part.1.start + part.1.count - s.1.val)
    ⟨0, positive, start, by simp, fun _ => by rw [one]; rfl, by simp⟩ fun (n, first) x ⟨i, less, named, before, first'⟩ step => ?_
  simp only [log_rs.compaction_end_loop.body, bind_ok_iff] at step
  obtain ⟨found, get, step⟩ := step
  have get := map_get_ok position_orders get (entries ▸ ascending)
  rw [entries] at get
  -- A file of the compaction that is there is the one with its name.
  have there : ∀ j < part.1.count, (part.1, j) ∈ files'.parts → ∃ file ∈ files, (layout part.1)[j]? = some file ∧ file.1.val = part.1.start + j :=
    fun j _ held => by
      obtain ⟨file, member, found⟩ := stores.part _ held
      exact ⟨file, member, found, (isLayout.get found).2.1⟩
  cases found with
  | none =>
    simp only [ok.injEq] at step; subst step
    refine ⟨by simp, fun _ complete => ?_⟩
    obtain ⟨file, member, _, named'⟩ := there i less (complete.2 i less)
    have := (get file.2).2 (by rwa [show n = file.1 from UScalar.eq_of_val_eq (by omega)])
    cases this
  | some file =>
    have member' := (get file).1 rfl
    obtain ⟨i', found⟩ := stores.inside separate member member' (by simp only; omega) (by simp only; omega)
    have facts := isLayout.get found
    have : i' = i := by have := facts.2.1; simp only at this; omega
    subst this
    have same : file.first.val = first.val := by
      rcases Nat.eq_zero_or_pos i' with zero | some
      · rw [first'.1 zero, facts.2.2.1 zero]
      · obtain ⟨j, rfl⟩ : ∃ j, i' = j + 1 := ⟨i' - 1, by omega⟩
        have before := List.getElem?_eq_getElem (show j < (layout part.1).length by omega)
        rw [first'.2 j _ rfl before, (facts.2.2.2.1 j _ rfl before).1]
    have now : (part.1, i') ∈ files'.parts := by
      rcases stores.file _ member' with ⟨w, held, named', isFile⟩ | ⟨other, held, found'⟩
      · have := separate.named part member w held
        have := isFile.first
        simp only at named' this
        rw [← named'] at this; exact absurd ⟨by omega, by omega⟩ (separate.named part member w held)
      · have get' := (separate.isLayout other held).get found'
        have := (separate.isLayout other held).count
        have same := separate.apart part member other held (by simp only at *; omega) (by simp only at *; omega)
        obtain ⟨c, j⟩ := other
        simp only at same get'
        subst same
        have : j = i' := by simp only at *; omega
        exact this ▸ held
    simp only [bind_ok_iff] at step
    obtain ⟨b, compared, step⟩ := step
    have compared := position_ne_ok compared
    rw [same] at compared
    rw [ite_eq_right (by simp [compared])] at step
    simp only [bind_ok_iff] at step
    obtain ⟨b', compared', step⟩ := step
    have compared' := position_compares.2.2.2 compared'
    simp only at facts
    split at step
    · rename_i final
      rw [compared'] at final
      have final : n.val ≤ file.last.val := by simpa using final
      have : i' + 1 = part.1.count := Classical.byContradiction fun more => by have := facts.2.2.2.2.1 (by omega); omega
      simp only [ok.injEq] at step; subst step
      refine ⟨fun last same => ?_, by simp⟩
      cases same
      refine ⟨⟨positive, fun j less => ?_⟩, by omega⟩
      rcases Nat.lt_or_ge j i' with small | large
      · exact before j small
      · exact (show j = i' by omega) ▸ now
    · rename_i more
      rw [compared'] at more
      have more : ¬ n.val ≤ file.last.val := by simpa using more
      have : i' + 1 ≠ part.1.count := fun final => by have := facts.2.2.2.2.2.1 final; omega
      simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨first₂, next, n₂, next', rfl⟩ := step
      have next := next_position_ok next; have next' := next_position_ok next'
      refine ⟨⟨i' + 1, by omega, by omega, fun j less => ?_, by omega, fun j g same held => ?_⟩, by simp only; omega⟩
      · rcases Nat.lt_or_ge j i' with small | large
        · exact before j small
        · exact (show j = i' by omega) ▸ now
      · have : j = i' := by omega
        subst this
        rw [found] at held; cases held; exact next

/-- The name `n` begins a complete compaction, or none. -/
theorem compaction_at_ok (stores : Stores value layout files files') (separate : Separate value layout files')
    {map : alloc.collections.btree.map.BTreeMap key_rs.Position (log_rs.File V) alloc.alloc.Global} (entries : map.entries = files)
    (ascending : files.Pairwise (·.1.val < ·.1.val)) {file} (there : file ∈ files) (earlier : file.2.first.val < file.1.val) {result}
    (h : log_rs.compaction_end map file.1 = ok result) :
    (∀ last, result = some last → ∃ c, IsComplete files' c ∧ file.1.val = c.start ∧ last.val + 1 = c.start + c.count) ∧
      (result = none → ∀ c, IsComplete files' c → c.start ≠ file.1.val) := by
  -- The first file of a complete compaction is `file` if it has its name.
  have start : ∀ c, IsComplete files' c → c.start = file.1.val → (layout c)[0]? = some file := fun c complete same => by
    obtain ⟨other, member, found⟩ := stores.part _ (complete.2 0 complete.1)
    have := ((separate.isLayout _ (complete.2 0 complete.1)).get found).2.1
    rwa [stores.unique other member file there (UScalar.eq_of_val_eq (by simp only at this; omega))] at found
  rcases stores.earlier separate there with ⟨_, part, member, found⟩ | ⟨same, _⟩
  · have facts := (separate.isLayout part member).get found
    rcases Nat.eq_zero_or_pos part.2 with zero | some'
    · have ok_ := compaction_end_ok stores separate entries ascending member (by have := facts.2.1; omega) h
      refine ⟨fun last same => ⟨part.1, (ok_.1 last same).1, by have := facts.2.1; omega, (ok_.1 last same).2⟩, fun none c complete same => ok_.2 none ?_⟩
      have isLayout := separate.isLayout _ (complete.2 0 complete.1)
      have := isLayout.count; have := (separate.isLayout part member).count
      have := facts.2.1
      have := separate.apart _ (complete.2 0 complete.1) part member (by simp only at *; omega) (by simp only at *; omega)
      simp only at this
      exact this ▸ complete
    · obtain ⟨j, equal⟩ : ∃ j, part.2 = j + 1 := ⟨part.2 - 1, by omega⟩
      have length := (separate.isLayout part member).length
      have before := facts.2.2.2.1 j _ equal (List.getElem?_eq_getElem (show j < (layout part.1).length by omega))
      have : result = none := by
        simp only [log_rs.compaction_end, bind_ok_iff, key_rs.Position.Insts.CoreDefaultDefault.default, ok.injEq, exists_eq_left'] at h
        obtain ⟨first, one, h⟩ := h
        have one := next_position_ok one
        unfold log_rs.compaction_end_loop at h
        rw [loop_ok] at h
        obtain ⟨x, step, h⟩ := h
        simp only [log_rs.compaction_end_loop.body, bind_ok_iff] at step
        obtain ⟨got, get, step⟩ := step
        have get := map_get_ok position_orders get (entries ▸ ascending)
        rw [entries] at get
        cases (get file.2).2 there
        simp only [bind_ok_iff] at step
        obtain ⟨b, compared, step⟩ := step
        have compared := position_ne_ok compared
        have : b = true := by rw [compared, one]; simp only [decide_eq_true_eq]; change _ ≠ 0 + 1; omega
        rw [this, ite_eq_left rfl] at step
        simp only [ok.injEq] at step; subst step
        exact h.symm
      refine ⟨by simp [this], fun _ c complete same => ?_⟩
      have := ((separate.isLayout _ (complete.2 0 complete.1)).get (start c complete same)).2.2.1 rfl
      omega
  · rw [same] at earlier; omega

/-- The compaction that a process reads, and the names of its files, which are none without one. -/
def IsLast (files' : Files) (c : Compaction) (start «end» : key_rs.Position) : Prop :=
  c = ⟨0, 0, 0, []⟩ ∧ start.val = 1 ∧ «end».val = 0 ∨ IsComplete files' c ∧ start.val = c.start ∧ «end».val + 1 = c.start + c.count

theorem last_compaction_ok (stores : Stores value layout files files') (separate : Separate value layout files')
    {map : alloc.collections.btree.map.BTreeMap key_rs.Position (log_rs.File V) alloc.alloc.Global} (entries : map.entries = files)
    (ascending : files.Pairwise (·.1.val < ·.1.val)) {start «end»} (h : log_rs.last_compaction map = ok (start, «end»)) :
    ∃ c, IsLast files' c start «end» ∧ ∀ other, files'.Complete other → other.start ≤ c.start := by
  simp only [log_rs.last_compaction, bind_ok_iff, key_rs.Position.Insts.CoreDefaultDefault.default, ok.injEq, exists_eq_left',
    SharedABTreeMap.Insts.CoreIterTraitsCollectIntoIteratorPairSharedAKSharedAVIter.into_iter] at h
  obtain ⟨one, isOne, h⟩ := h
  have isOne := next_position_ok isOne
  suffices ∃ c, IsLast files' c start «end» ∧ ∀ other, IsComplete files' other → other.start ≤ c.start by
    obtain ⟨c, last, most⟩ := this
    refine ⟨c, last, fun other complete => ?_⟩
    rcases complete with rfl | complete
    · exact Nat.zero_le _
    · exact most other complete
  refine loop_rule h (fun (iter, start, «end») => ∃ done, files = done ++ iter.entries ∧ ∃ c, IsLast files' c start «end» ∧
      ∀ other, IsComplete files' other → (∃ file ∈ done, file.1.val = other.start) → other.start ≤ c.start)
    (fun (start, «end») => ∃ c, IsLast files' c start «end» ∧ ∀ other, IsComplete files' other → other.start ≤ c.start)
    (fun s => s.1.entries.length) ⟨[], by simp [entries], ⟨0, 0, 0, []⟩, .inl ⟨rfl, isOne, rfl⟩, by simp⟩
    fun (iter, start, «end») x ⟨done, split, c, last, most⟩ step => ?_
  simp only [log_rs.last_compaction_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq,
    alloc.collections.btree.map.Iter.Insts.CoreIterTraitsIteratorIteratorPairSharedAKSharedAV.next] at step
  obtain ⟨o, next, ⟨rfl, rfl⟩, step⟩ := step
  cases remaining : iter.entries with
  | nil =>
    simp only [remaining, List.head?_nil, ok.injEq] at step; subst step
    rw [remaining, List.append_nil] at split
    refine ⟨c, last, fun other complete => most other complete ?_⟩
    obtain ⟨file, member, found⟩ := stores.part _ (complete.2 0 complete.1)
    exact ⟨file, split ▸ member, by have := ((separate.isLayout _ (complete.2 0 complete.1)).get found).2.1; simpa using this⟩
  | cons file l =>
    rw [remaining] at split
    have there : file ∈ files := by rw [split]; simp
    have split' : files = (done ++ [file]) ++ l := by rw [split]; simp
    have less : ∀ other ∈ done, other.1.val < file.1.val := fun other member =>
      (List.pairwise_append.1 (split ▸ ascending)).2.2 other member file (by simp)
    simp only [remaining, List.head?_cons, List.tail_cons] at step
    replace step : Std.bind (core.cmp.PartialOrd.lt.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition file.2.first file.1) _ = ok x := step
    simp only [bind_ok_iff] at step
    -- Without a new compaction, the last one remains.
    have same : (∀ other, IsComplete files' other → other.start ≠ file.1.val) →
        ∀ other, IsComplete files' other → (∃ f ∈ done ++ [file], f.1.val = other.start) → other.start ≤ c.start := by
      rintro none other complete ⟨f, member, equal⟩
      rcases List.mem_append.1 member with member | member
      · exact most other complete ⟨f, member, equal⟩
      · cases List.mem_singleton.1 member; exact absurd equal.symm (none other complete)
    obtain ⟨b, compared, step⟩ := step
    have compared := position_compares.1 compared
    split at step
    · rename_i earlier
      rw [compared] at earlier
      simp only [bind_ok_iff] at step
      obtain ⟨result, found, step⟩ := step
      have ⟨some', none'⟩ := compaction_at_ok stores separate entries ascending there (by simpa using earlier) found
      cases result with
      | none =>
        simp only [ok.injEq] at step; subst step
        exact ⟨⟨done ++ [file], split', c, last, same (none' rfl)⟩, by simp⟩
      | some last' =>
        simp only [ok.injEq] at step; subst step
        obtain ⟨c', complete, start', end'⟩ := some' last' rfl
        refine ⟨⟨done ++ [file], split', c', .inr ⟨complete, start', end'⟩, ?_⟩, by simp⟩
        rintro other _ ⟨f, member, equal⟩
        rcases List.mem_append.1 member with member | member
        · have := less f member; omega
        · cases List.mem_singleton.1 member; omega
    · rename_i later
      rw [compared] at later
      have later : ¬ file.2.first.val < file.1.val := by simpa using later
      simp only [ok.injEq] at step; subst step
      refine ⟨⟨done ++ [file], split', c, last, same fun other complete equal => later ?_⟩, by simp⟩
      obtain ⟨f, member, found⟩ := stores.part _ (complete.2 0 complete.1)
      have facts := (separate.isLayout _ (complete.2 0 complete.1)).get found
      have := stores.unique f member file there (UScalar.eq_of_val_eq (by have := facts.2.1; simp only at this; omega))
      exact this ▸ facts.2.2.2.2.2.2

/-! ## The events -/

def inside (start «end» : Nat) (file : key_rs.Position × log_rs.File V) : Bool := start ≤ file.1.val ∧ file.1.val ≤ «end»

/-- Whether `open` reads the events of a file: it is one of the compaction or a write after it. -/
def taken (start «end» : Nat) (file : key_rs.Position × log_rs.File V) : Bool :=
  inside start «end» file ∨ «end» < file.1.val ∧ file.2.first.val = file.1.val

def lastIn (files : List (key_rs.Position × log_rs.File V)) : Nat := (files.getLast?.map (·.2.last.val)).getD 0

variable (value) in
/-- What the log has after `open` has read some files. -/
structure HasRead (start «end» : Nat) (files : List (key_rs.Position × log_rs.File V)) (log : log_rs.Log V) : Prop where
  events : log.events.val = (files.filter (taken start «end»)).flatMap (·.2.events.val)
  current : IsIndex log.current.entries (viewLog value log.events.val)
  position : log.position.val = lastIn (files.filter (taken start «end»))
  compacted : log.compacted_to.val = lastIn (files.filter (inside start «end»))
  names : ∀ n ∈ log.files.elements, ∃ file ∈ files, file.1 = n ∧ ¬ (file.2.first = file.2.last ∧ file.2.events.val = [])
  idle : log.write = none ∧ log.compaction = none ∧ log.is_replaced = false ∧ log.pending = 0#usize

theorem push_events_ok {iter : alloc.vec.into_iter.IntoIter (log_rs.Ordered V)} {log log' : log_rs.Log V}
    (h : log_rs.Log.open_loop0_loop0 iter log = ok log') : ∃ events current, log' = { log with events, current } ∧
      events.val = log.events.val ++ alloc.vec.Vec.val iter ∧
      ∀ view, IsIndex log.current.entries view → IsIndex current.entries (view ++ viewLog value (alloc.vec.Vec.val iter)) := by
  refine loop_rule h (fun (iter', log') => ∃ done, alloc.vec.Vec.val iter = done ++ alloc.vec.Vec.val iter' ∧ ∃ events current,
      log' = { log with events, current } ∧ events.val = log.events.val ++ done ∧
      ∀ view, IsIndex log.current.entries view → IsIndex current.entries (view ++ viewLog value done))
    (fun log' => ∃ events current, log' = { log with events, current } ∧ events.val = log.events.val ++ alloc.vec.Vec.val iter ∧
      ∀ view, IsIndex log.current.entries view → IsIndex current.entries (view ++ viewLog value (alloc.vec.Vec.val iter)))
    (fun s => (alloc.vec.Vec.val s.1).length) ⟨[], rfl, log.events, log.current, rfl, by simp, fun view h => by simpa [viewLog] using h⟩
    fun (iter', log') x ⟨done, split, events, current, same, added, index⟩ step => ?_
  subst same
  simp only [log_rs.Log.open_loop0_loop0.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_owned_ok called
  cases remaining : alloc.vec.Vec.val iter' with
  | nil =>
    rw [remaining] at head split; subst head
    simp only [List.head?_nil, ok.injEq] at step; subst step
    rw [split, List.append_nil]
    exact ⟨events, current, rfl, added, index⟩
  | cons event l =>
    rw [remaining] at head tail split; subst head
    simp only [List.head?_cons, bind_ok_iff, ok.injEq] at step
    obtain ⟨log₁, pushed, rfl⟩ := step
    obtain ⟨events', current', rfl, added', index'⟩ := push_event_ok (value := value) pushed
    refine ⟨⟨done ++ [event], by simp [split, tail], events', current', rfl, by rw [added', added, List.append_assoc], fun view h => ?_⟩, by simp [tail]⟩
    simpa [viewLog] using index' _ (index view h)

theorem lastIn_append (files : List (key_rs.Position × log_rs.File V)) (file : key_rs.Position × log_rs.File V) : lastIn (files ++ [file]) = file.2.last.val := by
  simp [lastIn]

theorem read_files_ok {iter : alloc.collections.btree.map.IntoIter key_rs.Position (log_rs.File V) alloc.alloc.Global} {start «end» : key_rs.Position}
    {log : log_rs.Log V} {result} (first : HasRead value start.val «end».val [] log) (h : log_rs.Log.open_loop0 iter start «end» log = ok result) :
    (∀ log', result = .Ok log' → HasRead value start.val «end».val iter.entries log' ∧ log'.durable = log'.position) ∧
      ((∀ before file rest, iter.entries.filter (taken start.val «end».val) = before ++ file :: rest → file.2.first.val ≤ lastIn before + 1) →
        ∀ p, result ≠ .Err p) := by
  refine loop_rule h (fun (iter', log') => ∃ done, iter.entries = done ++ iter'.entries ∧ HasRead value start.val «end».val done log')
    (fun result => (∀ log', result = .Ok log' → HasRead value start.val «end».val iter.entries log' ∧ log'.durable = log'.position) ∧
      ((∀ before file rest, iter.entries.filter (taken start.val «end».val) = before ++ file :: rest → file.2.first.val ≤ lastIn before + 1) →
        ∀ p, result ≠ .Err p))
    (fun s => s.1.entries.length) ⟨[], rfl, first⟩ fun (iter', log₀) x ⟨done, split, read⟩ step => ?_
  simp only [log_rs.Log.open_loop0.body, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq,
    alloc.collections.btree.map.IntoIter.Insts.CoreIterTraitsIteratorIteratorPair.next] at step
  obtain ⟨o, next, ⟨rfl, rfl⟩, step⟩ := step
  cases remaining : iter'.entries with
  | nil =>
    simp only [remaining, List.head?_nil, ok.injEq] at step; subst step
    rw [remaining, List.append_nil] at split
    rw [split]
    refine ⟨?_, by simp⟩
    rintro log' same
    cases same
    exact ⟨{ read with }, rfl⟩
  | cons entry l =>
    obtain ⟨n, file⟩ := entry
    rw [remaining] at split
    simp only [remaining, List.head?_cons, List.tail_cons] at step
    simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
    obtain ⟨b, compared, isInside, compared', log₁, file₁, first', opening, isOpening, log₂, second, step⟩ := step
    have compared := position_compares.2.1 compared
    have isInside' : isInside = inside start.val «end».val (n, file) := by
      split at compared'
      · rename_i yes
        rw [compared] at yes; have yes : start.val ≤ n.val := by simpa using yes
        rw [position_compares.2.1 compared']; simp [inside, yes]
      · rename_i no
        simp only [ok.injEq] at compared'
        rw [compared] at no; have no : ¬ start.val ≤ n.val := by simpa using no
        rw [← compared']; simp [inside, no]
    have first' : file₁ = file ∧ log₁.compacted_to.val = lastIn ((done ++ [(n, file)]).filter (inside start.val «end».val)) ∧
        log₁.events = log₀.events ∧ log₁.current = log₀.current ∧ log₁.position = log₀.position ∧ log₁.files = log₀.files ∧
        log₁.write = log₀.write ∧ log₁.compaction = log₀.compaction ∧ log₁.is_replaced = log₀.is_replaced ∧ log₁.pending = log₀.pending := by
      rw [List.filter_append]
      split at first'
      · rename_i yes
        simp only [bind_ok_iff, ok.injEq, Prod.mk.injEq] at first'
        obtain ⟨_, _, _, _, rfl, rfl⟩ := first'
        rw [List.filter_cons_of_pos (by rw [← isInside', yes]), List.filter_nil, lastIn_append]
        exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
      · rename_i no
        simp only [ok.injEq, Prod.mk.injEq] at first'
        obtain ⟨rfl, rfl⟩ := first'
        rw [List.filter_cons_of_neg (by rw [← isInside']; exact no), List.filter_nil, List.append_nil]
        exact ⟨rfl, read.compacted, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
    obtain ⟨rfl, compacted, events, current, position, names, write, compaction, replaced, pending⟩ := first'
    have isOpening := is_opening_ok isOpening
    have second : (∀ m ∈ log₂.files.elements, ∃ other ∈ done ++ [(n, file₁)], other.1 = m ∧ ¬ (other.2.first = other.2.last ∧ other.2.events.val = [])) ∧
        log₂.compacted_to = log₁.compacted_to ∧
        log₂.events = log₁.events ∧ log₂.current = log₁.current ∧ log₂.position = log₁.position ∧
        log₂.write = log₁.write ∧ log₂.compaction = log₁.compaction ∧ log₂.is_replaced = log₁.is_replaced ∧ log₂.pending = log₁.pending := by
      have old : ∀ m ∈ log₁.files.elements, ∃ other ∈ done ++ [(n, file₁)], other.1 = m ∧ ¬ (other.2.first = other.2.last ∧ other.2.events.val = []) :=
        fun m member => by
          obtain ⟨other, held, rest⟩ := read.names m (names ▸ member)
          exact ⟨other, List.mem_append_left _ held, rest⟩
      split at second
      · simp only [ok.injEq] at second; subst second
        exact ⟨old, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
      · rename_i no
        simp only [bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq] at second
        obtain ⟨_, set, inserted, _, _, rfl⟩ := second
        refine ⟨fun m member => ?_, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
        rcases ((set_insert_ok position_orders inserted).1 m).1 member with rfl | member
        · exact ⟨(m, file₁), by simp, rfl, mt isOpening.2 no⟩
        · exact old m member
    obtain ⟨names', compacted', events', current', position', write', compaction', replaced', pending'⟩ := second
    have split' : iter.entries = (done ++ [(n, file₁)]) ++ l := by rw [split]; simp
    -- The file is not read.
    have skip : ¬ taken start.val «end».val (n, file₁) = true → HasRead value start.val «end».val (done ++ [(n, file₁)]) log₂ := fun no => by
      have same : (done ++ [(n, file₁)]).filter (taken start.val «end».val) = done.filter (taken start.val «end».val) := by
        rw [List.filter_append, List.filter_cons_of_neg no, List.filter_nil, List.append_nil]
      exact ⟨by rw [same, events', events, read.events], by rw [current', current, events', events]; exact read.current,
        by rw [same, position', position, read.position], by rw [compacted', compacted], names',
        by rw [write', write, compaction', compaction, replaced', replaced, pending', pending]; exact read.idle⟩
    -- The file is read.
    have use : taken start.val «end».val (n, file₁) = true → ∀ log₃, log_rs.Log.open_loop0_loop0 file₁.events { log₂ with position := file₁.last } = ok log₃ →
        HasRead value start.val «end».val (done ++ [(n, file₁)]) log₃ := fun yes log₃ pushed => by
      obtain ⟨events₃, current₃, rfl, added, index⟩ := push_events_ok (value := value) pushed
      have same : (done ++ [(n, file₁)]).filter (taken start.val «end».val) = done.filter (taken start.val «end».val) ++ [(n, file₁)] := by
        rw [List.filter_append, List.filter_cons_of_pos yes, List.filter_nil]
      refine ⟨?_, ?_, by rw [same, lastIn_append], by rw [← compacted, ← compacted'], names',
        by dsimp only; rw [write', write, compaction', compaction, replaced', replaced, pending', pending]; exact read.idle⟩
      · dsimp only; rw [added, same, List.flatMap_append, events', events, read.events]; simp
      · have := index (viewLog value log₀.events.val) (by dsimp only; rw [current', current]; exact read.current)
        dsimp only; rw [added, events', events, viewLog, List.map_append]; exact this
    -- A file that is read does not begin after a missing position.
    have missing : taken start.val «end».val (n, file₁) = true → ∀ {p : key_rs.Position} {b : Bool}, key_rs.Position.next log₂.position = ok p →
        core.cmp.PartialOrd.gt.trait_default key_rs.Position.Insts.CoreCmpPartialOrdPosition file₁.first p = ok b → b = true →
        ¬ ∀ before file rest, iter.entries.filter (taken start.val «end».val) = before ++ file :: rest → file.2.first.val ≤ lastIn before + 1 := by
      intro yes p b next compared is linked
      have := linked (done.filter (taken start.val «end».val)) (n, file₁) (l.filter (taken start.val «end».val))
        (by rw [split, List.filter_append, List.filter_cons_of_pos yes])
      rw [position_compares.2.2.1 compared, next_position_ok next, position', position, read.position] at is
      simp only [decide_eq_true_eq] at is this; omega
    split at step
    · rename_i yes
      have use := use (by simp [taken, ← isInside', yes]); have missing := @missing (by simp [taken, ← isInside', yes])
      simp only [bind_ok_iff] at step
      obtain ⟨p, next, b₂, compared₂, step⟩ := step
      split at step
      · rename_i is
        simp only [ok.injEq] at step; subst step
        exact ⟨by simp, fun linked => absurd linked (missing next compared₂ is)⟩
      · simp only [bind_ok_iff, ok.injEq, alloc.vec.IntoIteratorVec.into_iter] at step
        obtain ⟨_, whole, log₃, pushed, rfl⟩ := step
        cases Result.ok_injective whole
        exact ⟨⟨_, split', use _ pushed⟩, by simp⟩
    · rename_i no
      simp only [bind_ok_iff] at step
      obtain ⟨b₂, compared₂, step⟩ := step
      have compared₂ := position_compares.2.2.1 compared₂
      split at step
      · rename_i after
        rw [compared₂] at after
        simp only [bind_ok_iff] at step
        obtain ⟨b₃, compared₃, step⟩ := step
        have compared₃ := position_eq_ok compared₃
        split at step
        · rename_i same
          rw [compared₃] at same
          have yes : taken start.val «end».val (n, file₁) = true := by
            simp only [taken, decide_eq_true_eq]; exact .inr ⟨by simpa using after, by simpa using same⟩
          simp only [bind_ok_iff] at step
          obtain ⟨p, next, b₄, compared₄, step⟩ := step
          split at step
          · rename_i is
            simp only [ok.injEq] at step; subst step
            exact ⟨by simp, fun linked => absurd linked (missing yes next compared₄ is)⟩
          · simp only [bind_ok_iff, ok.injEq, alloc.vec.IntoIteratorVec.into_iter] at step
            obtain ⟨_, whole, log₃, pushed, rfl⟩ := step
            cases Result.ok_injective whole
            exact ⟨⟨_, split', use yes _ pushed⟩, by simp⟩
        · rename_i other
          rw [compared₃] at other
          simp only [ok.injEq] at step; subst step
          refine ⟨⟨_, split', skip ?_⟩, by simp⟩
          simp only [taken, ← isInside', no, Bool.false_eq_true, false_or, decide_eq_true_eq, not_and]
          intro _; simpa using other
      · rename_i before
        rw [compared₂] at before
        simp only [ok.injEq] at step; subst step
        refine ⟨⟨_, split', skip ?_⟩, by simp⟩
        simp only [taken, ← isInside', no, Bool.false_eq_true, false_or, decide_eq_true_eq, not_and]
        intro after; simp [after] at before

/-- Two lists in the order of the names are equal if they have the same files. -/
theorem ascending_ext {a b : List (key_rs.Position × log_rs.File V)} (ha : a.Pairwise (·.1.val < ·.1.val)) (hb : b.Pairwise (·.1.val < ·.1.val))
    (same : ∀ file, file ∈ a ↔ file ∈ b) : a = b := by
  have nodup : ∀ {l : List (key_rs.Position × log_rs.File V)}, l.Pairwise (·.1.val < ·.1.val) → l.Nodup := fun h =>
    List.Pairwise.imp (fun less equal => by subst equal; exact Nat.lt_irrefl _ less) h
  exact ((List.perm_ext_iff_of_nodup (nodup ha) (nodup hb)).2 same).eq_of_pairwise (fun _ _ _ _ x y => absurd x (Nat.lt_asymm y)) ha hb

/-- Writes in the order of their names have the events of those of the protocol. -/
theorem writes_ok {writes : List File} {files : List (key_rs.Position × log_rs.File V)} (ha : files.Pairwise (·.1.val < ·.1.val))
    (hb : writes.Pairwise (·.first < ·.first)) (left : ∀ file ∈ files, ∃ w ∈ writes, file.1.val = w.first ∧ IsFile value file.2 w)
    (right : ∀ w ∈ writes, ∃ file ∈ files, file.1.val = w.first ∧ IsFile value file.2 w) :
    viewLog value (files.flatMap (·.2.events.val)) = (historyOf (batchesOf writes)).log ∧ lastIn files = Protocol.lastOf writes ∧
      ∀ before file rest, files = before ++ file :: rest → ∃ before' w rest', writes = before' ++ w :: rest' ∧ file.2.first.val = w.first ∧
        lastIn before = Protocol.lastOf before' ∧ (before = [] ↔ before' = []) := by
  induction files generalizing writes with
  | nil =>
    cases writes with
    | nil => exact ⟨rfl, rfl, by simp⟩
    | cons w _ => obtain ⟨_, member, _⟩ := right w (by simp); simp at member
  | cons file files ih =>
    cases writes with
    | nil => obtain ⟨_, member, _⟩ := left file (by simp); simp at member
    | cons w writes =>
      have ⟨laterA, ha⟩ := List.pairwise_cons.1 ha
      have ⟨laterB, hb⟩ := List.pairwise_cons.1 hb
      have isFile : file.1.val = w.first ∧ IsFile value file.2 w := by
        obtain ⟨w', member, same, isFile⟩ := left file (by simp)
        obtain ⟨file', member', same', _⟩ := right w (by simp)
        rcases List.mem_cons.1 member with rfl | member
        · exact ⟨same, isFile⟩
        · have := laterB w' member
          rcases List.mem_cons.1 member' with rfl | member'
          · omega
          · have := laterA file' member'; omega
      have ⟨events, last, links⟩ := ih ha hb (fun f member => by
          obtain ⟨w', member', same, isFile'⟩ := left f (by simp [member])
          rcases List.mem_cons.1 member' with rfl | member'
          · have := laterA f member; omega
          · exact ⟨w', member', same, isFile'⟩)
        (fun w' member => by
          obtain ⟨f, member', same, isFile'⟩ := right w' (by simp [member])
          rcases List.mem_cons.1 member' with rfl | member'
          · have := laterB w' member; omega
          · exact ⟨f, member', same, isFile'⟩)
      refine ⟨?_, ?_, fun before f rest split => ?_⟩
      · have := viewLog_tags value isFile.2.events
        rw [show w :: writes = [w] ++ writes from rfl, Protocol.batchesOf_append, Protocol.historyOf_append, Protocol.log_append, ← events]
        rw [List.flatMap_cons, viewLog, List.map_append]
        refine congrArg₂ _ ?_ rfl
        rw [show batchesOf [w] = w.batches by simp [batchesOf]]; exact this
      · cases files with
        | nil =>
          cases writes with
          | nil => simp [lastIn, Protocol.lastOf, isFile.2.last]
          | cons w' _ =>
            obtain ⟨other, member, same, _⟩ := right w' (by simp)
            cases List.mem_singleton.1 member
            have := laterB w' (by simp); omega
        | cons f files =>
          cases writes with
          | nil =>
            obtain ⟨other, member, same, _⟩ := left f (by simp)
            cases List.mem_singleton.1 member
            have := laterA f (by simp); omega
          | cons w' writes => simpa [lastIn, Protocol.lastOf] using last
      · cases before with
        | nil =>
          simp only [List.nil_append, List.cons.injEq] at split
          obtain ⟨rfl, rfl⟩ := split
          exact ⟨[], w, writes, rfl, isFile.2.first, rfl, by simp⟩
        | cons g before =>
          simp only [List.cons_append, List.cons.injEq] at split
          obtain ⟨rfl, split⟩ := split
          obtain ⟨before', w', rest', split', first, last, empty⟩ := links before f rest split
          refine ⟨w :: before', w', rest', by rw [split']; rfl, first, ?_, by simp⟩
          cases before with
          | nil => rw [empty.1 rfl]; simp [lastIn, Protocol.lastOf, isFile.2.last]
          | cons a before =>
            cases before' with
            | nil => simp at empty
            | cons a' before' => simpa [lastIn, Protocol.lastOf] using last

theorem IsLayout.ascending {c : Compaction} {files : List (key_rs.Position × log_rs.File V)} (h : IsLayout value c files) :
    files.Pairwise (·.1.val < ·.1.val) := by
  have : (files.map (·.1.val)).Pairwise (· < ·) := by rw [h.names]; exact List.pairwise_lt_range'
  exact List.pairwise_map.1 this

/-- What `open` returns is what the protocol reads. -/
theorem open_ok (stores : Stores value layout files files') (separate : Separate value layout files')
    {map : alloc.collections.btree.map.BTreeMap key_rs.Position (log_rs.File V) alloc.alloc.Global} (entries : map.entries = files)
    (ascending : files.Pairwise (·.1.val < ·.1.val)) {blobs result} (h : log_rs.Log.open map blobs = ok result) :
    ∃ c, files'.Complete c ∧ (∀ other, files'.Complete other → other.start ≤ c.start) ∧ ∀ writes, files'.Read c writes →
      (∀ log, result = .Ok log → viewLog value log.events.val = c.log ++ (historyOf (batchesOf writes)).log ∧
        (∀ event ∈ log.events.val, ∃ file ∈ files, event ∈ file.2.events.val) ∧
        IsIndex log.current.entries (viewLog value log.events.val) ∧ (writes ≠ [] → log.position.val = Protocol.lastOf writes) ∧ log.durable = log.position ∧
        log.compacted_to.val = c.last ∧
        (∀ n ∈ log.files.elements, ∃ file ∈ files, file.1 = n ∧ ¬ (file.2.first = file.2.last ∧ file.2.events.val = [])) ∧
        log.write = none ∧ log.compaction = none ∧ log.is_replaced = false ∧ log.pending = 0#usize) ∧
      ((∀ before w rest, writes = before ++ w :: rest → w.first = (if before = [] then c.last else Protocol.lastOf before) + 1) → ∀ n, result ≠ .Err n) := by
  simp only [log_rs.Log.open, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, alloc.collections.btree.map.BTreeMapKVGlobal.new,
    key_rs.Position.Insts.CoreDefaultDefault.default, alloc.collections.btree.set.BTreeSetTGlobal.new, exists_eq_left',
    alloc.collections.btree.map.BTreeMap.Insts.CoreIterTraitsCollectIntoIteratorPairIntoIter.into_iter] at h
  obtain ⟨start, «end», found, h⟩ := h
  obtain ⟨c, last, most⟩ := last_compaction_ok stores separate entries ascending found
  have read := read_files_ok (value := value) ⟨by simp, by simp [IsIndex, Ascending, viewLog, Log.current], rfl, rfl, by simp, rfl, rfl, rfl, rfl⟩ h
  rw [show (⟨map.entries⟩ : alloc.collections.btree.map.IntoIter key_rs.Position (log_rs.File V) alloc.alloc.Global).entries = files from entries] at read
  have complete : files'.Complete c := last.imp (·.1) (·.1)
  refine ⟨c, complete, most, fun writes isRead => ?_⟩
  -- The files of the compaction.
  have compaction : viewLog value ((files.filter (inside start.val «end».val)).flatMap (·.2.events.val)) = c.log ∧
      lastIn (files.filter (inside start.val «end».val)) = c.last ∧ (∀ file ∈ files, «end».val < file.1.val → c.last < file.1.val ∨ file.1 ≠ file.2.first) ∧
      ∀ before file rest, files.filter (inside start.val «end».val) = before ++ file :: rest → file.2.first.val = lastIn before + 1 := by
    rcases last with ⟨rfl, start', end'⟩ | ⟨isComplete, start', end'⟩
    · have : files.filter (inside start.val «end».val) = [] := List.filter_eq_nil_iff.2 fun file _ => by simp [inside, start', end']; omega
      rw [this]
      exact ⟨rfl, rfl, fun file _ later => .inl (by simp only; omega), by simp⟩
    · have part := isComplete.2 0 isComplete.1
      have isLayout : IsLayout value c (layout c) := separate.isLayout _ part
      have ⟨positive, room⟩ := isLayout.count
      have equal : files.filter (inside start.val «end».val) = layout c := by
        refine ascending_ext (List.Pairwise.filter _ ascending) isLayout.ascending fun file => ?_
        rw [List.mem_filter]
        constructor
        · rintro ⟨there, within⟩
          have within : start.val ≤ file.1.val ∧ file.1.val ≤ «end».val := by simpa [inside] using within
          obtain ⟨i, found⟩ := stores.inside separate part there (by simp only; omega) (by simp only at *; omega)
          exact List.mem_of_getElem? found
        · intro member
          obtain ⟨i, found⟩ := List.mem_iff_getElem?.1 member
          have facts := isLayout.get found
          obtain ⟨file', there, found'⟩ := stores.part _ (isComplete.2 i facts.1)
          simp only at found'
          rw [found] at found'; cases found'
          exact ⟨there, by simp [inside]; omega⟩
      rw [equal]
      refine ⟨?_, ?_, fun file there later => ?_, fun before file rest split => ?_⟩
      · have := isLayout.isCompaction.events; rwa [List.flatMap_map] at this
      · have length := isLayout.length
        have final := List.getElem?_eq_getElem (show c.count - 1 < (layout c).length by omega)
        have := (isLayout.get final).2.2.2.2.2.1 (by omega)
        rw [lastIn, List.getLast?_eq_getElem?, length, final]; exact this
      · rcases stores.earlier separate there with ⟨earlier, _⟩ | ⟨same, w, member, isFile⟩
        · exact .inr fun same => by rw [same] at earlier; omega
        · have := separate.named _ part w member
          have := isFile.first
          simp only at *; rw [← same] at this
          exact .inl (by omega)
      · have there : (layout c)[before.length]? = some file := by rw [split]; simp
        have facts := isLayout.get there
        rcases before.eq_nil_or_concat with rfl | ⟨before, g, rfl⟩
        · exact facts.2.2.1 rfl
        · rw [List.concat_eq_append] at *
          rw [lastIn_append]
          exact (facts.2.2.2.1 before.length g (by simp) (by rw [split]; simp)).1
  have after : «end».val ≤ c.last := by
    rcases last with ⟨rfl, _, end'⟩ | ⟨isComplete, _, end'⟩
    · simp [end']
    · have := (separate.isLayout _ (isComplete.2 0 isComplete.1)).count; simp only at this; omega
  let later (file : key_rs.Position × log_rs.File V) : Bool := «end».val < file.1.val ∧ file.2.first.val = file.1.val
  have split : files.filter (taken start.val «end».val) = files.filter (inside start.val «end».val) ++ files.filter later := by
    refine ascending_ext (List.Pairwise.filter _ ascending) (List.pairwise_append.2 ⟨List.Pairwise.filter _ ascending, List.Pairwise.filter _ ascending, ?_⟩) fun file => ?_
    · intro a ha b hb
      have ha := (List.mem_filter.1 ha).2; have hb := (List.mem_filter.1 hb).2
      simp only [inside, later, decide_eq_true_eq] at ha hb; omega
    · simp only [List.mem_append, List.mem_filter, taken, later, decide_eq_true_eq]; exact and_or_left
  have ⟨events, position, links⟩ := writes_ok (value := value) (writes := writes) (List.Pairwise.filter later ascending) isRead.inOrder
    (fun file member => by
      obtain ⟨there, isLater⟩ := List.mem_filter.1 member
      simp only [later, decide_eq_true_eq] at isLater
      rcases stores.earlier separate there with ⟨earlier, _⟩ | ⟨same, w, member, isFile⟩
      · omega
      · have named : file.1.val = w.first := by rw [same]; exact isFile.first
        exact ⟨w, (isRead.isAfter w).2 ⟨member, named ▸ (compaction.2.2.1 file there isLater.1).resolve_right (not_not.2 same)⟩, named, isFile⟩)
    (fun w member => by
      obtain ⟨member, less⟩ := (isRead.isAfter w).1 member
      obtain ⟨file, there, same, isFile⟩ := stores.write w member
      have named : file.1.val = w.first := by rw [same]; exact isFile.first
      exact ⟨file, List.mem_filter.2 ⟨there, by simp only [later, decide_eq_true_eq]; exact ⟨by omega, by rw [← same]⟩⟩, named, isFile⟩)
  refine ⟨fun log same => ?_, fun chained => read.2 fun before file rest equal => ?_⟩
  swap
  · rw [split] at equal
    rcases List.append_eq_append_iff.1 equal with ⟨more, equal, equal'⟩ | ⟨more, equal, equal'⟩
    · obtain ⟨before', w, rest', split', first, last', empty⟩ := links more file rest equal'
      rw [first, chained before' w rest' split', equal]
      split
      · rename_i none; rw [empty.2 none, List.append_nil, compaction.2.1]
      · rename_i some'
        rw [← last', lastIn, lastIn, List.getLast?_append_of_ne_nil _ (mt empty.1 some')]
    · cases more with
      | nil =>
        rw [List.append_nil] at equal
        obtain ⟨before', w, rest', split', first, last', empty⟩ := links [] file rest equal'.symm
        rw [first, chained before' w rest' split', ite_eq_left (empty.1 rfl), ← equal, compaction.2.1]
      | cons g more =>
        simp only [List.cons_append, List.cons.injEq] at equal'
        obtain ⟨rfl, _⟩ := equal'
        rw [compaction.2.2.2 before file more equal]
  obtain ⟨read, durable⟩ := read.1 log same
  refine ⟨?_, fun event member => ?_, read.current, fun some => ?_, durable, read.compacted.trans compaction.2.1, read.names, read.idle⟩
  · rw [read.events, split, List.flatMap_append, viewLog, List.map_append]
    exact congrArg₂ _ compaction.1 events
  · rw [read.events] at member
    obtain ⟨file, there, member⟩ := List.mem_flatMap.1 member
    exact ⟨file, (List.mem_filter.1 there).1, member⟩
  · rw [read.position, split, ← position]
    have : files.filter later ≠ [] := by
      intro none
      obtain ⟨w, member⟩ := List.exists_mem_of_ne_nil _ some
      obtain ⟨member, less⟩ := (isRead.isAfter w).1 member
      obtain ⟨file, there, same, isFile⟩ := stores.write w member
      have named : file.1.val = w.first := by rw [same]; exact isFile.first
      have := List.filter_eq_nil_iff.1 none file there
      simp only [later, decide_eq_true_eq] at this
      exact this ⟨by omega, by rw [← same]⟩
    rw [lastIn, lastIn, List.getLast?_append_of_ne_nil _ this]

/-! ## `next` -/

theorem position_max_ok {a b c : key_rs.Position} (h : core.cmp.Ord.max.trait_default key_rs.Position.Insts.CoreCmpOrd a b = ok c) :
    a.val ≤ c.val ∧ b.val ≤ c.val ∧ (c = a ∨ c = b) := by
  simp only [core.cmp.Ord.max.trait_default, core.cmp.Ord.max.default, core.cmp.Ord.max_body, bind_ok_iff] at h
  obtain ⟨less, compared, h⟩ := h
  have compared := position_compares.1 compared
  split at h <;> rename_i less <;> rw [compared] at less <;> simp only [ok.injEq] at h <;> subst h
  · have : b.val < a.val := by simpa using less
    exact ⟨Nat.le_refl _, by omega, .inl rfl⟩
  · have : ¬ b.val < a.val := by simpa using less
    exact ⟨by omega, Nat.le_refl _, .inr rfl⟩

theorem next_name_ok {map : alloc.collections.btree.map.BTreeMap key_rs.Position (log_rs.File V) alloc.alloc.Global} {n : key_rs.Position}
    (h : log_rs.next map = ok n) : (∀ file ∈ map.entries, file.2.last.val < n.val) ∧ (n.val = 1 ∨ ∃ file ∈ map.entries, file.2.last.val + 1 = n.val) := by
  simp only [log_rs.next, bind_ok_iff, key_rs.Position.Insts.CoreDefaultDefault.default, ok.injEq, exists_eq_left',
    alloc.collections.btree.map.BTreeMap.values] at h
  obtain ⟨last, found, next⟩ := h
  have next := next_position_ok next
  suffices (∀ file ∈ map.entries, file.2.last.val ≤ last.val) ∧ (last.val = 0 ∨ ∃ file ∈ map.entries, file.2.last.val = last.val) by
    refine ⟨fun file member => by have := this.1 file member; omega, this.2.imp (by omega) fun ⟨file, member, same⟩ => ⟨file, member, by omega⟩⟩
  refine loop_rule found (fun (iter, last) => ∃ done, map.entries = done ++ iter.entries ∧ (∀ file ∈ done, file.2.last.val ≤ last.val) ∧
      (last.val = 0 ∨ ∃ file ∈ map.entries, file.2.last.val = last.val))
    (fun last => (∀ file ∈ map.entries, file.2.last.val ≤ last.val) ∧ (last.val = 0 ∨ ∃ file ∈ map.entries, file.2.last.val = last.val))
    (fun s => s.1.entries.length) ⟨[], rfl, by simp, .inl rfl⟩ fun (iter, last) x ⟨done, split, less, there⟩ step => ?_
  simp only [log_rs.next_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair, ok.injEq, Prod.mk.injEq,
    alloc.collections.btree.map.Values.Insts.CoreIterTraitsIteratorIteratorSharedAV.next] at step
  obtain ⟨o, next, ⟨rfl, rfl⟩, step⟩ := step
  cases remaining : iter.entries with
  | nil =>
    simp only [remaining, List.head?_nil, Option.map_none, ok.injEq] at step; subst step
    rw [remaining, List.append_nil] at split
    exact ⟨split ▸ less, there⟩
  | cons file l =>
    simp only [remaining, List.head?_cons, Option.map_some, List.tail_cons, bind_ok_iff, ok.injEq] at step
    obtain ⟨last', most, rfl⟩ := step
    have ⟨left, right, one⟩ := position_max_ok most
    rw [remaining] at split
    refine ⟨⟨done ++ [file], by simp [split], fun f member => ?_, ?_⟩, by simp⟩
    · rcases List.mem_append.1 member with member | member
      · have := less f member; omega
      · cases List.mem_singleton.1 member; exact right
    · rcases one with rfl | rfl
      · exact there
      · exact .inr ⟨file, by rw [split]; simp, rfl⟩

end Locket.Code
