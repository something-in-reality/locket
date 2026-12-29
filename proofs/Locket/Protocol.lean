import Locket.Spec

/-!
# Protocol

Processes that open the log, the storage that they share, and hosts that compute batches from what they have read. The names
are those of `crates/protocol/src/log.rs`. Compaction and expiry are not part of it yet.

Every message can arrive late, more than once or never, and a process can end at any time: there is no step for this, because
no step has to happen. The storage creates a file only if its name does not exist, and lists every file that it has created.
-/

namespace Locket.Protocol

/-- The entries of a log up to a position, which can be within an entry. -/
def upto (position : Nat) (log : Log) : Log :=
  log.map fun entry => { entry with events := entry.events.take (position + 1 - entry.position) }

/-- What a reader has received: the log up to a position. A page of current events ends with an entry; one of the events that
follow a position can end within an entry. -/
structure Page where
  (position : Nat) (log : Log) (isCurrent : Bool)

/-- The events of a transaction, computed from the log as it was after a position. Two batches have different ids. -/
structure Batch where
  (id after : Nat) (reads : List Key) (transaction : Transaction) (events : List Event)
  /-- The last position that the caller has read. The caller ignores a reply with an earlier one. -/
  last : Nat

def Batch.hasRead (batch : Batch) (key : Key) : Prop := ∃ read ∈ batch.reads, read <+: key

/-- Whether a later event of a key prevents the append. -/
def Batch.Conflicts (batch : Batch) (key : Key) : Prop := batch.hasRead key ∨ ∃ event ∈ batch.events, event.key = key

/-- What a batch of a transaction names as read, besides what the component reads. `c` is the current configuration. -/
def states (c : Configuration) : Transaction → List Key
  | .deploy _ => [["failed"], ["request"], ["command"]]
  | .observe .. | .answer .. => []
  | .call _ (some _) => [["configuration"]]
  | .call name none => ["configuration"] :: ["handled", name] ::
      ((c.apps.lookup name).elim [] (·.handles)).map (["failed", name] ++ ·)

/-- A batch is computed from `page`. A component reads each value when it needs it, so `value` can be from other pages. -/
structure Batch.Computed (code : String → Component) (pages : Page → Prop) (batch : Batch) (page : Page)
    (value : Key → Option Value) : Prop where
  fromPage : pages page ∧ batch.after ≤ page.position ∧ page.position ≤ batch.last
  fromPages : ∀ key, batch.hasRead key → ∃ other, pages other ∧ batch.after ≤ other.position ∧ other.position ≤ batch.last ∧
    value key = other.log.value key
  events : batch.events = batch.transaction.run (fun name input _ => code name input value) page.log
  /-- `reads` names everything that the component has read: with the same values, the events are the same. -/
  reads : ∀ value', (∀ key, batch.hasRead key → value' key = value key) →
    batch.events = batch.transaction.run (fun name input _ => code name input value') page.log
  states : states page.log.configuration batch.transaction ⊆ batch.reads
  /-- Only the call that handles an event reads the events after a position. -/
  isCurrent : page.isCurrent ∨ ∃ name, batch.transaction = .call name none
  /-- A batch without events is sent only for a web request, whose response depends on what the call has read. -/
  isEmpty : batch.events = [] → ∃ name request, batch.transaction = .call name (some request)

/-- A batch and the position of its first event. -/
structure Ordered where
  (position : Nat) (batch : Batch)

def Ordered.entry (ordered : Ordered) : Entry := ⟨ordered.position, ordered.batch.transaction, ordered.batch.events⟩
def Ordered.last (ordered : Ordered) : Nat := ordered.position + ordered.batch.events.length - 1

/-- The batches in a range of positions. `process` is the sender, which the storage does not know. -/
structure File where
  (first last : Nat) (batches : List Ordered) (process : Nat)

deriving instance DecidableEq for Batch, Ordered, File

def File.isOpening (file : File) : Prop := file.first = file.last ∧ file.batches = []

/-- The log of a process: the files that it has read or created, and the batches that are not durable yet. -/
structure Process where
  (files : List File) (pending : List Ordered := []) (write : Option File := none) (isReplaced : Bool := false)

def lastOf (files : List File) : Nat := (files.getLast?.map (·.last)).getD 0
def batchesOf (files : List File) : List Ordered := files.flatMap (·.batches)

def Process.durable (process : Process) : Nat := lastOf process.files
def Process.position (process : Process) : Nat := (process.pending.getLast?.map (·.last)).getD process.durable
def Process.batches (process : Process) : List Ordered := batchesOf process.files ++ process.pending
def Process.log (process : Process) : Log := process.batches.map (·.entry)
/-- Whether the process has created its opening, and is not known to be replaced. -/
def Process.isOpen (process : Process) : Prop :=
  process.isReplaced = false ∧ ∀ file, process.write = some file → ¬ file.isOpening

/-- Whether a position is not within a batch. -/
def Process.isBetween (process : Process) (position : Nat) : Prop :=
  ∀ ordered ∈ process.batches, ordered.position ≤ position → ordered.last ≤ position

/-- What a process returns for a read. -/
def Process.pages (process : Process) (page : Page) : Prop := page.position ≤ process.position ∧
  page.log = upto page.position process.log ∧ (page.isCurrent → process.isBetween page.position)

/-- Whether nothing that a batch depends on has changed up to a position. -/
def Process.accepts (process : Process) (batch : Batch) (position : Nat) : Prop :=
  ∀ event ∈ process.log.events, batch.after < event.2 → event.2 ≤ position → ¬ batch.Conflicts event.1.key

def Process.append (process : Process) (batch : Batch) : Process :=
  { process with pending := process.pending ++ [⟨process.position + 1, batch⟩] }

/-- The file of a write has the first batches that are not durable. -/
def Process.file (process : Process) (id count : Nat) : File :=
  let batches := process.pending.take count
  ⟨process.durable + 1, (batches.getLast?.map (·.last)).getD process.durable, batches, id⟩

/-- The file of the write is stored. -/
def Process.created (process : Process) (file : File) : Process :=
  { process with files := process.files ++ [file], pending := process.pending.drop file.batches.length, write := none }

/-- An acknowledged batch, and the position of its first event or, without one, that of the process. -/
structure Reply where
  (batch : Batch) (position : Nat)

structure State where
  /-- The files of the storage in the order of their creation. -/
  files : List File := []
  /-- What was sent: the files to create, the pages, the batches and the acknowledgements. -/
  (requests : List File := []) (pages : List Page := []) (batches : List Batch := []) (replies : List Reply := [])
  processes : Nat → Option Process := fun _ => none

def State.set (s : State) (id : Nat) (process : Process) : State :=
  { s with processes := fun other => if other = id then some process else s.processes other }

/-- The log that a process reads which opens it. -/
def State.log (s : State) : Log := (batchesOf s.files).map (·.entry)

/-- Whether a process can receive a batch: from another host, or from an app of its own. -/
def State.has (s : State) (code : String → Component) (process : Process) (batch : Batch) : Prop :=
  batch ∈ s.batches ∨ ∃ page value, batch.Computed code process.pages page value

inductive Step (code : String → Component) (s : State) : State → Prop
  /-- A process reads all files, and requests to create the next one. -/
  | opening (id file) : s.processes id = none → file = ⟨lastOf s.files + 1, lastOf s.files + 1, [], id⟩ →
      Step code s { s.set id { files := s.files, write := some file } with requests := file :: s.requests }
  /-- A request to create a file arrives, and the name does not exist. -/
  | store (file) : file ∈ s.requests → (∀ other ∈ s.files, other.first ≠ file.first) →
      Step code s { s with files := s.files ++ [file] }
  /-- The storage answers that it has created the file. -/
  | created (id process file) : s.processes id = some process → process.write = some file → file ∈ s.files →
      Step code s (s.set id (process.created file))
  /-- The storage answers that the name exists, and the file is not an opening: then it is that of the process. -/
  | exists (id process file other) : s.processes id = some process → process.isOpen → process.write = some file →
      other ∈ s.files → other.first = file.first → ¬ other.isOpening → Step code s (s.set id (process.created file))
  /-- The process finds another file with the name that it creates next. -/
  | replaced (id process other) : s.processes id = some process → other ∈ s.files → other.first = process.durable + 1 →
      process.write = none ∨ other.isOpening → Step code s (s.set id { process with isReplaced := true })
  | write (id process count) : s.processes id = some process → process.isOpen → process.write = none → 0 < count →
      process.pending ≠ [] → Step code s { s.set id { process with write := some (process.file id count) } with
        requests := process.file id count :: s.requests }
  /-- A process answers a host when all that the page contains is durable. -/
  | read (id process page) : s.processes id = some process → process.isOpen → process.pages page →
      page.position ≤ process.durable → Step code s { s with pages := page :: s.pages }
  | compute (batch page value) : batch.Computed code (· ∈ s.pages) page value →
      Step code s { s with batches := batch :: s.batches }
  /-- A batch of a host arrives. An app of the log host reads and appends before the events are durable. -/
  | append (id process batch) : s.processes id = some process → process.isOpen → s.has code process batch →
      batch.events ≠ [] → process.accepts batch process.position → Step code s (s.set id (process.append batch))
  /-- A process acknowledges a batch that is durable, or one without events if nothing has changed. -/
  | reply (id process batch position) : s.processes id = some process → process.isOpen →
      ⟨position, batch⟩ ∈ batchesOf process.files ∨ s.has code process batch ∧ batch.events = [] ∧ batch.last ≤ position ∧
        position ≤ process.durable ∧ process.isBetween position ∧ process.accepts batch position →
      Step code s { s with replies := ⟨batch, position⟩ :: s.replies }

inductive Reachable (code : String → Component) : State → Prop
  | start : Reachable code {}
  | step (s s') : Reachable code s → Step code s s' → Reachable code s'

/-- The protocol refines the specification: each step leaves the log of the storage as it is, or continues it validly. -/
def Refines (code : String → Component) : Prop := ∀ s s', Reachable code s → Step code s s' →
  Valid code s.log ∧ s.log <+: s'.log ∧ Valid code s'.log

/-- What has left a process remains: a page is a beginning of the log, and an acknowledged transaction has run in it. -/
def Durable (code : String → Component) : Prop := ∀ s, Reachable code s →
  (∀ page ∈ s.pages, page.log.events = s.log.events.filter (·.2 ≤ page.position)) ∧
  ∀ reply ∈ s.replies, ⟨reply.position, reply.batch⟩ ∈ batchesOf s.files ∨
    reply.batch.events = [] ∧ reply.batch.transaction.run code (upto reply.position s.log) = []

end Locket.Protocol
