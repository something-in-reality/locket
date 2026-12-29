import Locket.Code.Funs
import Locket.Protocol

/-!
# The system that runs the code

Each process runs the translated functions of `crates/protocol/src/log.rs`. The rest is what they are given: a storage that has
their files, and callers that perform each action and report the outcome. A call that panics is no step, so the process takes none
after it.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket

variable {V : Type} (value : V → Value)

/-- An event of the specification. `value` is the value that the bytes of the code stand for. -/
def viewEvent (event : log_rs.Event V) : Locket.Event :=
  ⟨event.key.val, if event.is_removal then none else some (value event.value)⟩

def view (event : log_rs.Ordered V) : Locket.Event × Nat := (viewEvent value event.event, event.position.val)

def viewLog (events : List (log_rs.Ordered V)) : Log := events.map (view value)

/-- A batch of the code has the events of one of the protocol, which has the transaction besides. -/
structure IsBatch (batch : log_rs.Batch V) (batch' : Protocol.Batch) : Prop where
  id : batch.id.val = batch'.id
  after : batch.after.val = batch'.after
  reads : batch.reads.val.map (·.val) = batch'.reads
  events : batch.events.val.map (viewEvent value) = batch'.events

structure Process (V : Type) where
  log : log_rs.Log V
  /-- The action whose outcome the caller has not reported. -/
  action : Option (log_rs.Action V) := none
  /-- The files of a compaction that the caller stores. -/
  parts : Option (List (key_rs.Position × log_rs.File V)) := none
  /-- What was read, and the batches with the positions that `append` has returned. The caller sends them when they are durable. -/
  (pages : List Protocol.Page := []) (replies : List (Protocol.Batch × key_rs.Position) := [])

structure State (V : Type) where
  files : List (key_rs.Position × log_rs.File V) := []
  /-- What was sent to the storage: files to create, each with the process, files to write, and names to delete. -/
  (requests : List (Nat × log_rs.File V) := []) (parts : List (key_rs.Position × log_rs.File V) := [])
  deletions : List key_rs.Position := []
  /-- What the storage has confirmed. -/
  (created : List (Nat × log_rs.File V) := []) (stored : List (key_rs.Position × log_rs.File V) := [])
  /-- What was sent to hosts, and by them. -/
  (pages : List Protocol.Page := []) (batches : List Protocol.Batch := []) (replies : List (Protocol.Batch × key_rs.Position) := [])
  /-- Every batch that a process has received. -/
  received : List Protocol.Batch := []
  processes : Nat → Option (Process V) := fun _ => none

def State.set (t : State V) (id : Nat) (process : Process V) : State V :=
  { t with processes := fun other => if other = id then some process else t.processes other }

/-- The map that a process reads from the storage. -/
def State.IsRead (t : State V) (files : alloc.collections.btree.map.BTreeMap key_rs.Position (log_rs.File V) alloc.alloc.Global) : Prop :=
  files.entries.Pairwise (·.1.val < ·.1.val) ∧ ∀ file, file ∈ files.entries ↔ file ∈ t.files

variable (code : String → Component)

inductive Step (clone : core.clone.Clone V) (t : State V) : State V → Prop
  | opening (id : Nat) (files) (n : key_rs.Position) (file) : t.IsRead files → log_rs.next files = ok n → log_rs.File.opening V n = ok file →
      Step clone t { t with requests := (id, file) :: t.requests }
  /-- The file of the opening is created and still the last one. -/
  | opened (id files) (n n' : key_rs.Position) (file blobs log) : t.processes id = none → log_rs.File.opening V n = ok file → (id, file) ∈ t.created →
      t.IsRead files → key_rs.Position.next n = ok n' → log_rs.next files = ok n' → log_rs.Log.open files blobs = ok (.Ok log) →
      Step clone t (t.set id { log })
  | create (id file) : (id, file) ∈ t.requests → (∀ other ∈ t.files, other.1 ≠ file.first) →
      Step clone t { t with files := (file.first, file) :: t.files, created := (id, file) :: t.created }
  | put (file) : file ∈ t.parts →
      Step clone t { t with files := file :: t.files.filter (·.1 ≠ file.1), stored := file :: t.stored }
  | delete (n) : n ∈ t.deletions → Step clone t { t with files := t.files.filter (·.1 ≠ n) }
  | poll (id process now action log) : t.processes id = some process → process.action = none →
      log_rs.Log.poll clone process.log now = ok (action, log) →
      Step clone t { t.set id { process with log, action := match action with | .Wait _ => none | _ => some action } with
        requests := match action with | .Create _ file => (id, file) :: t.requests | _ => t.requests }
  | created (id process n file log) : t.processes id = some process → process.action = some (.Create n file) → (id, file) ∈ t.created →
      log_rs.Log.created clone process.log = ok log → Step clone t (t.set id { process with log, action := none })
  /-- The caller reads the file that has the name, whether it could not create one or the action was to look for one. -/
  | exists (id process n file log) : t.processes id = some process →
      ((∃ file, process.action = some (.Create n file)) ∨ process.action = some (.Look n)) → (n, file) ∈ t.files →
      log_rs.Log.exists clone process.log file = ok log → Step clone t (t.set id { process with log, action := none })
  | missing (id process n) : t.processes id = some process → process.action = some (.Look n) →
      Step clone t (t.set id { process with action := none })
  | compact (id process files log) : t.processes id = some process → process.parts = none →
      log_rs.Log.compact clone process.log = ok (some files, log) →
      Step clone t { t.set id { process with log, parts := some files.val } with parts := files.val ++ t.parts }
  | compacted (id process files now names blobs log) : t.processes id = some process → process.parts = some files →
      (∀ file ∈ files, file ∈ t.stored) → log_rs.Log.impl.compacted clone process.log now = ok ((names, blobs), log) →
      Step clone t { t.set id { process with log, parts := none } with deletions := names.elements ++ t.deletions }
  /-- `current` and `following` return a part of these events, as `current_ok` and `following_ok` state. -/
  | read (id process) (page : Protocol.Page) : t.processes id = some process → page.position ≤ process.log.position.val →
      page.log = Protocol.upto page.position (viewLog value process.log.events.val) →
      (page.isCurrent → page.position = process.log.position.val) →
      Step clone t (t.set id { process with pages := page :: process.pages })
  | page (id process page) (position : key_rs.Position) : t.processes id = some process → page ∈ process.pages → position.val = page.position →
      log_rs.Log.is_durable clone process.log position = ok true → Step clone t { t with pages := page :: t.pages }
  | compute (batch page next values) : batch.Computed code (· ∈ t.pages) page next values →
      Step clone t { t with batches := batch :: t.batches }
  /-- A batch arrives from a host, or from an app of the process. Two batches have different ids. -/
  | append (id process batch batch' time now result log) : t.processes id = some process → IsBatch value batch batch' →
      (batch' ∈ t.batches ∨ ∃ page next values, batch'.Computed code (· ∈ process.pages) page next values) →
      (∀ other ∈ t.received, other.id = batch'.id → other = batch') →
      log_rs.Log.append clone process.log batch time now = ok (result, log) →
      Step clone t { t.set id { process with log, replies := match result with
          | .Ok position => (batch', position) :: process.replies
          | .Err _ => process.replies } with received := batch' :: t.received }
  /-- The caller of a batch without events ignores a position before the last one that it has read. -/
  | reply (id process batch position) : t.processes id = some process → (batch, position) ∈ process.replies →
      log_rs.Log.is_durable clone process.log position = ok true → (batch.events = [] → batch.last ≤ position.val) →
      Step clone t { t with replies := (batch, position) :: t.replies }

inductive Reachable (clone : core.clone.Clone V) : State V → Prop
  | start : Reachable clone {}
  | step (t t') : Reachable clone t → Step value code clone t t' → Reachable clone t'

end Locket.Code
