module
public import Aeneas
@[expose] public section

/-!
# Types of the standard library

A map is the list of its entries, and a set that of its elements, each in ascending order. An iterator is the list of what
remains.
-/

open Aeneas Aeneas.Std Result

structure alloc.collections.btree.map.BTreeMap (K V A : Type) where
  entries : List (K × V)

structure alloc.collections.btree.map.Iter (K V : Type) where
  entries : List (K × V)

structure alloc.collections.btree.map.IntoIter (K V A : Type) where
  entries : List (K × V)

structure alloc.collections.btree.map.Values (K V : Type) where
  entries : List (K × V)

structure alloc.collections.btree.map.Range (K V : Type) where
  entries : List (K × V)

structure alloc.collections.btree.set.BTreeSet (T A : Type) where
  elements : List T

structure alloc.collections.btree.set.Iter (T : Type) where
  elements : List T

structure alloc.collections.btree.set.IntoIter (T A : Type) where
  elements : List T
