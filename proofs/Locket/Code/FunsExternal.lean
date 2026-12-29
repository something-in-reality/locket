module
public import Aeneas
public import Locket.Code.Types
@[expose] public section

/-!
# Functions of the standard library

Definitions of the functions that `crates/protocol` calls and Aeneas does not define. They are assumed to do what the standard
library documents.
-/

open Aeneas Aeneas.Std Result

namespace locket

/-! ## Order -/

/-- The lexicographic order. -/
def compareLists {T : Type _} (cmp : T → T → Result Ordering) : List T → List T → Result Ordering
  | [], [] => ok .eq
  | [], _ :: _ => ok .lt
  | _ :: _, [] => ok .gt
  | a :: rest, b :: rest' => do
    let order ← cmp a b
    match order with
    | .eq => compareLists cmp rest rest'
    | other => ok other

def comparePartially {T : Type _} (cmp : T → T → Result (Option Ordering)) : List T → List T → Result (Option Ordering)
  | [], [] => ok (some .eq)
  | [], _ :: _ => ok (some .lt)
  | _ :: _, [] => ok (some .gt)
  | a :: rest, b :: rest' => do
    let order ← cmp a b
    match order with
    | some .eq => comparePartially cmp rest rest'
    | other => ok other

def Array.Insts.CoreCmpPartialOrdArray.partial_cmp {T : Type _} {N : Std.Usize} (inst : core.cmp.PartialOrd T T)
    (a b : Array T N) : Result (Option Ordering) := comparePartially inst.partial_cmp a.val b.val

def Array.Insts.CoreCmpPartialOrdArray.gt {T : Type _} {N : Std.Usize} (inst : core.cmp.PartialOrd T T)
    (a b : Array T N) : Result Bool := core.cmp.PartialOrd.gt_body (partial_cmp inst) a b

def Array.Insts.CoreCmpPartialOrdArray.ge {T : Type _} {N : Std.Usize} (inst : core.cmp.PartialOrd T T)
    (a b : Array T N) : Result Bool := core.cmp.PartialOrd.ge_body (partial_cmp inst) a b

def Array.Insts.CoreCmpPartialOrdArray.le {T : Type _} {N : Std.Usize} (inst : core.cmp.PartialOrd T T)
    (a b : Array T N) : Result Bool := core.cmp.PartialOrd.le_body (partial_cmp inst) a b

def Array.Insts.CoreCmpPartialOrdArray.lt {T : Type _} {N : Std.Usize} (inst : core.cmp.PartialOrd T T)
    (a b : Array T N) : Result Bool := core.cmp.PartialOrd.lt_body (partial_cmp inst) a b

def Array.Insts.CoreCmpOrd.cmp {T : Type _} {N : Std.Usize} (inst : core.cmp.Ord T) (a b : Array T N) : Result Ordering :=
  compareLists inst.cmp a.val b.val

def alloc.vec.Vec.Insts.CoreCmpOrd.cmp {T : Type _} (_ : Type _) (inst : core.cmp.Ord T) (a b : alloc.vec.Vec T) :
    Result Ordering := compareLists inst.cmp a.val b.val

def Shared0A.Insts.CoreCmpOrd.cmp {A : Type _} (inst : core.cmp.Ord A) (a b : A) : Result Ordering := inst.cmp a b

/-! ## Strings

The order of `String` in Rust is that of its bytes in UTF-8, which is that of its code points. -/

def alloc.string.String.Insts.CoreCmpPartialEqString.eq (a b : String) : Result Bool := ok (a = b)

def alloc.string.String.Insts.CoreCmpOrd.cmp (a b : String) : Result Ordering := ok (compare a b)

def alloc.string.String.Insts.CoreCmpPartialOrdString.partial_cmp (a b : String) : Result (Option Ordering) :=
  ok (some (compare a b))

def alloc.string.String.Insts.CoreCmpEq.assert_fields_are_eq (_ : String) : Result Unit := ok ()

def alloc.string.String.Insts.CoreCloneClone.clone (a : String) : Result String := ok a

/-! ## Values, options, vectors and slices -/

def Shared0T.Insts.CoreBorrowBorrow.borrow {T : Type _} (a : T) : Result T := ok a

def core.mem.take {T : Type _} (inst : core.default.Default T) (a : T) : Result (T × T) := do
  let empty ← inst.default
  ok (a, empty)

def core.ops.range.RangeFrom.Insts.CoreOpsRangeRangeBounds.end_bound {T : Type _} (_ : core.ops.range.RangeFrom T) :
    Result (core.ops.range.Bound T) := ok .Unbounded

def core.ops.range.RangeFrom.Insts.CoreOpsRangeRangeBounds.start_bound {T : Type _} (range : core.ops.range.RangeFrom T) :
    Result (core.ops.range.Bound T) := ok (.Included range.start)

def core.option.Option.Insts.CoreCloneClone.clone {T : Type _} (inst : core.clone.Clone T) : Option T → Result (Option T)
  | none => ok none
  | some a => do
    let a ← inst.clone a
    ok (some a)

def SharedAVec.Insts.CoreIterTraitsCollectIntoIteratorSharedATIter.into_iter {T : Type _} (_ : Type _) (v : alloc.vec.Vec T) :
    Result (core.slice.iter.Iter T) := ok ⟨v.slice, 0⟩

def alloc.vec.Vec.Insts.CoreDefaultDefault.default (T : Type _) : Result (alloc.vec.Vec T) := ok (alloc.vec.Vec.new T)

/-- The result of `partition_point` for a slice that `is_before` does not partition. The documentation leaves it open. -/
opaque unspecified {T : Type _} (elements : List T) (is_before : List Bool) : Std.Usize

def core.slice.Slice.partition_point {T P : Type _} (inst : core.ops.function.FnMut P T Bool) (s : Slice T) (is_before : P) :
    Result Std.Usize := do
  let results ← s.val.mapM fun a => do
    let (result, _) ← inst.call_mut is_before a
    ok result
  let before := (results.takeWhile id).length
  if results ≠ results.takeWhile id ++ List.replicate (results.length - before) false then ok (unspecified s.val results)
  else if h : before ≤ Usize.max then ok (Usize.ofNatCore before (by scalar_tac)) else fail .panic

def core.option.Option.Insts.CoreOpsTry_traitTry.branch {T : Type _} :
    Option T → Result (core.ops.control_flow.ControlFlow (Option Never) T)
  | none => ok (.Break none)
  | some a => ok (.Continue a)

def core.option.Option.Insts.CoreOpsTry_traitFromResidualOptionNever.from_residual (T : Type _) (_ : Option Never) :
    Result (Option T) := ok none

/-! ## Maps -/

/-- Inserts an entry before the first one with a greater key, or replaces the value of its key. -/
def insertEntry {K V : Type} (cmp : K → K → Result Ordering) (k : K) (v : V) : List (K × V) → Result (Option V × List (K × V))
  | [] => ok (none, [(k, v)])
  | (k', v') :: entries => do
    let order ← cmp k k'
    match order with
    | .lt => ok (none, (k, v) :: (k', v') :: entries)
    | .eq => ok (some v', (k', v) :: entries)
    | .gt => do
      let (old, entries) ← insertEntry cmp k v entries
      ok (old, (k', v') :: entries)

def removeEntry {K V : Type} (cmp : K → Result Ordering) : List (K × V) → Result (Option V × List (K × V))
  | [] => ok (none, [])
  | (k, v) :: entries => do
    let order ← cmp k
    match order with
    | .eq => ok (some v, entries)
    | _ => do
      let (old, entries) ← removeEntry cmp entries
      ok (old, (k, v) :: entries)

def findEntry {K V : Type} (cmp : K → Result Ordering) : List (K × V) → Result (Option V)
  | [] => ok none
  | (k, v) :: entries => do
    let order ← cmp k
    match order with
    | .eq => ok (some v)
    | _ => findEntry cmp entries

/-- Compares `a` with what is borrowed from a key. -/
def borrowed {K Q : Type} (cmp : Q → Q → Result Ordering) (borrow : core.borrow.Borrow K Q) (a : Q) (k : K) : Result Ordering := do
  let b ← borrow.borrow k
  cmp a b

/-- Whether a key is in a range of keys. -/
def isInside {T : Type} (cmp : T → T → Result Ordering) (start «end» : core.ops.range.Bound T) (k : T) : Result Bool := do
  let isAfter : Bool ← match start with
    | .Included a => do let order ← cmp a k; ok (order ≠ .gt)
    | .Excluded a => do let order ← cmp a k; ok (order = .lt)
    | .Unbounded => ok true
  let isBefore : Bool ← match «end» with
    | .Included b => do let order ← cmp k b; ok (order ≠ .gt)
    | .Excluded b => do let order ← cmp k b; ok (order = .lt)
    | .Unbounded => ok true
  ok (isAfter && isBefore)

def alloc.collections.btree.map.BTreeMapKVGlobal.new (K V : Type) :
    Result (alloc.collections.btree.map.BTreeMap K V alloc.alloc.Global) := ok ⟨[]⟩

section
variable {K V A Q : Type}

def alloc.collections.btree.map.BTreeMap.get (_ : core.alloc.AllocatorClone A) (borrow : core.borrow.Borrow K Q) (_ : core.cmp.Ord K) (inst : core.cmp.Ord Q)
    (map : alloc.collections.btree.map.BTreeMap K V A) (k : Q) : Result (Option V) :=
  findEntry (borrowed inst.cmp borrow k) map.entries

def alloc.collections.btree.map.BTreeMap.contains_key (_ : core.alloc.AllocatorClone A) (borrow : core.borrow.Borrow K Q) (_ : core.cmp.Ord K)
    (inst : core.cmp.Ord Q) (map : alloc.collections.btree.map.BTreeMap K V A) (k : Q) : Result Bool := do
  let value ← findEntry (borrowed inst.cmp borrow k) map.entries
  ok value.isSome

def alloc.collections.btree.map.BTreeMap.insert (_ : core.alloc.AllocatorClone A) (inst : core.cmp.Ord K) (map : alloc.collections.btree.map.BTreeMap K V A)
    (k : K) (v : V) : Result (Option V × alloc.collections.btree.map.BTreeMap K V A) := do
  let (old, entries) ← insertEntry inst.cmp k v map.entries
  ok (old, ⟨entries⟩)

def alloc.collections.btree.map.BTreeMap.remove (_ : core.alloc.AllocatorClone A) (borrow : core.borrow.Borrow K Q) (_ : core.cmp.Ord K) (inst : core.cmp.Ord Q)
    (map : alloc.collections.btree.map.BTreeMap K V A) (k : Q) :
    Result (Option V × alloc.collections.btree.map.BTreeMap K V A) := do
  let (old, entries) ← removeEntry (borrowed inst.cmp borrow k) map.entries
  ok (old, ⟨entries⟩)

def alloc.collections.btree.map.BTreeMap.range {T R : Type} (_ : core.alloc.AllocatorClone A) (inst : core.cmp.Ord T) (borrow : core.borrow.Borrow K T)
    (_ : core.cmp.Ord K) (bounds : core.ops.range.RangeBounds R T) (map : alloc.collections.btree.map.BTreeMap K V A)
    (range : R) : Result (alloc.collections.btree.map.Range K V) := do
  let start ← bounds.start_bound range
  let «end» ← bounds.end_bound range
  let entries ← map.entries.filterM fun (k, _) => do
    let k ← borrow.borrow k
    isInside inst.cmp start «end» k
  ok ⟨entries⟩

def alloc.collections.btree.map.BTreeMap.values (_ : core.alloc.AllocatorClone A) (map : alloc.collections.btree.map.BTreeMap K V A) :
    Result (alloc.collections.btree.map.Values K V) := ok ⟨map.entries⟩

def SharedABTreeMap.Insts.CoreIterTraitsCollectIntoIteratorPairSharedAKSharedAVIter.into_iter (_ : core.alloc.AllocatorClone A)
    (map : alloc.collections.btree.map.BTreeMap K V A) : Result (alloc.collections.btree.map.Iter K V) := ok ⟨map.entries⟩

def alloc.collections.btree.map.BTreeMap.Insts.CoreIterTraitsCollectIntoIteratorPairIntoIter.into_iter (_ : core.alloc.AllocatorClone A)
    (map : alloc.collections.btree.map.BTreeMap K V A) : Result (alloc.collections.btree.map.IntoIter K V A) := ok ⟨map.entries⟩

def alloc.collections.btree.map.IntoIter.Insts.CoreIterTraitsIteratorIteratorPair.next (_ : core.alloc.AllocatorClone A)
    (iter : alloc.collections.btree.map.IntoIter K V A) :
    Result (Option (K × V) × alloc.collections.btree.map.IntoIter K V A) := ok (iter.entries.head?, ⟨iter.entries.tail⟩)
end

def alloc.collections.btree.map.Iter.Insts.CoreIterTraitsIteratorIteratorPairSharedAKSharedAV.next {K V : Type}
    (iter : alloc.collections.btree.map.Iter K V) : Result (Option (K × V) × alloc.collections.btree.map.Iter K V) :=
  ok (iter.entries.head?, ⟨iter.entries.tail⟩)

def alloc.collections.btree.map.Values.Insts.CoreIterTraitsIteratorIteratorSharedAV.next {K V : Type}
    (iter : alloc.collections.btree.map.Values K V) : Result (Option V × alloc.collections.btree.map.Values K V) :=
  ok (iter.entries.head?.map (·.2), ⟨iter.entries.tail⟩)

def alloc.collections.btree.map.Range.Insts.CoreIterTraitsIteratorIteratorPairSharedAKSharedAV.next {K V : Type}
    (iter : alloc.collections.btree.map.Range K V) : Result (Option (K × V) × alloc.collections.btree.map.Range K V) :=
  ok (iter.entries.head?, ⟨iter.entries.tail⟩)

/-! ## Sets

A set has the operations of a map without values. -/

def entriesOf {T : Type} (elements : List T) : List (T × Unit) := elements.map (·, ())

def alloc.collections.btree.set.BTreeSetTGlobal.new (T : Type) :
    Result (alloc.collections.btree.set.BTreeSet T alloc.alloc.Global) := ok ⟨[]⟩

def alloc.collections.btree.set.BTreeSetTGlobal.Insts.CoreDefaultDefault.default (T : Type) :
    Result (alloc.collections.btree.set.BTreeSet T alloc.alloc.Global) := ok ⟨[]⟩

section
variable {T A Q : Type}

def alloc.collections.btree.set.BTreeSet.contains (_ : core.alloc.AllocatorClone A) (borrow : core.borrow.Borrow T Q) (_ : core.cmp.Ord T) (inst : core.cmp.Ord Q)
    (set : alloc.collections.btree.set.BTreeSet T A) (a : Q) : Result Bool := do
  let value ← findEntry (borrowed inst.cmp borrow a) (entriesOf set.elements)
  ok value.isSome

def alloc.collections.btree.set.BTreeSet.insert (_ : core.alloc.AllocatorClone A) (inst : core.cmp.Ord T) (set : alloc.collections.btree.set.BTreeSet T A)
    (a : T) : Result (Bool × alloc.collections.btree.set.BTreeSet T A) := do
  let (old, entries) ← insertEntry inst.cmp a () (entriesOf set.elements)
  ok (old.isNone, ⟨entries.map (·.1)⟩)

def alloc.collections.btree.set.BTreeSet.remove (_ : core.alloc.AllocatorClone A) (borrow : core.borrow.Borrow T Q) (_ : core.cmp.Ord T) (inst : core.cmp.Ord Q)
    (set : alloc.collections.btree.set.BTreeSet T A) (a : Q) : Result (Bool × alloc.collections.btree.set.BTreeSet T A) := do
  let (old, entries) ← removeEntry (borrowed inst.cmp borrow a) (entriesOf set.elements)
  ok (old.isSome, ⟨entries.map (·.1)⟩)

def alloc.collections.btree.set.BTreeSet.is_empty (_ : core.alloc.AllocatorClone A) (set : alloc.collections.btree.set.BTreeSet T A) : Result Bool :=
  ok set.elements.isEmpty

def alloc.collections.btree.set.BTreeSet.Insts.CoreIterTraitsCollectIntoIteratorTIntoIter.into_iter (_ : core.alloc.AllocatorClone A)
    (set : alloc.collections.btree.set.BTreeSet T A) : Result (alloc.collections.btree.set.IntoIter T A) := ok ⟨set.elements⟩

def SharedABTreeSet.Insts.CoreIterTraitsCollectIntoIteratorSharedATIter.into_iter (_ : core.alloc.AllocatorClone A)
    (set : alloc.collections.btree.set.BTreeSet T A) : Result (alloc.collections.btree.set.Iter T) := ok ⟨set.elements⟩

def alloc.collections.btree.set.IntoIter.Insts.CoreIterTraitsIteratorIterator.next (_ : core.alloc.AllocatorClone A)
    (iter : alloc.collections.btree.set.IntoIter T A) : Result (Option T × alloc.collections.btree.set.IntoIter T A) :=
  ok (iter.elements.head?, ⟨iter.elements.tail⟩)
end

def alloc.collections.btree.set.Iter.Insts.CoreIterTraitsIteratorIteratorSharedAT.next {T : Type}
    (iter : alloc.collections.btree.set.Iter T) : Result (Option T × alloc.collections.btree.set.Iter T) :=
  ok (iter.elements.head?, ⟨iter.elements.tail⟩)

end locket
