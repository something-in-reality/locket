import Locket.Spec

/-!
# Protocol

Processes that open the log, the storage that they share, and hosts that compute batches from what they have read. The names
are those of `crates/protocol/src/log.rs`.

Every message can arrive late, more than once or never, and a process can end at any time: there is no step for this, because
no step has to happen. The storage creates a file of a write only if its name does not exist, and lists every file that it has.
A process can also continue after another one has opened the log. The implementation ends it then, but no theorem depends on this.
-/

namespace Locket.Protocol

/-! ## Hosts -/

def upto (position : Nat) (log : Log) : Log := log.filter (·.2 ≤ position)

/-- What a reader has received: events up to a position. A page of current events has them as they were at this position. One of
the events that follow a position can end within a batch. -/
structure Page where
  (position : Nat) (log : Log) (isCurrent : Bool)

/-- The positions that a page does not have. Their events have expired. -/
def Page.expired (page : Page) : List Nat := (List.range (page.position + 1)).filter (· ∉ page.log.map (·.2))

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
  | .call _ (some _) _ => [["configuration"]]
  | .call name none _ => ["configuration"] :: ((c.apps.lookup name).elim [] (·.handles)).flatMap fun type =>
      [["handled", name] ++ type, ["failed", name] ++ type]

/-- Whether the caller of a batch can use a page of current events. -/
def Batch.Uses (batch : Batch) (page : Page) : Prop :=
  page.isCurrent ∧ batch.after ≤ page.position ∧ page.position ≤ batch.last

/-- What a host has read by one page or several, each after the position of the one before. They can be from different processes. -/
inductive Received (pages : Page → Prop) : Page → Prop
  | page (page) : pages page → Received pages page
  | «then» (page next) : Received pages page → pages next → page.position ≤ next.position →
      Received pages ⟨next.position, page.log ++ next.log.filter (page.position < ·.2), false⟩

/-- A batch is computed from `page`, and an app takes its next event from `next`. A component reads each value when it needs it,
so `value` can be from other pages. -/
structure Batch.Computed (code : String → Component) (pages : Page → Prop) (batch : Batch) (page next : Page)
    (value : Key → Option Value) : Prop where
  fromPage : pages page ∧ batch.Uses page
  fromNext : Received pages next ∧ ∀ name expired, batch.transaction = .call name none expired → expired = next.expired
  fromPages : ∀ key, batch.hasRead key → ∃ other, pages other ∧ batch.Uses other ∧ value key = other.log.value key
  events : batch.events = batch.transaction.run (fun name input _ => code name input value) page.log next.log
  /-- `reads` names everything that the component has read: with the same values, the events are the same. -/
  reads : ∀ value', (∀ key, batch.hasRead key → value' key = value key) →
    batch.events = batch.transaction.run (fun name input _ => code name input value') page.log next.log
  states : states page.log.configuration batch.transaction ⊆ batch.reads
  /-- A batch without events is sent only for a web request, whose response depends on what the call has read. -/
  isEmpty : batch.events = [] → ∃ name request expired, batch.transaction = .call name (some request) expired

/-! ## Pages of one history -/

/-- Whether a compaction keeps enough: the last event of a key is kept, unless it is a removal and no event of the key is. -/
def Keeps (log kept : Log) : Prop := kept.Sublist log ∧ ∀ key, kept.findRev? (·.1.key = key) = log.findRev? (·.1.key = key) ∨
  log.current key = none ∧ kept.findRev? (·.1.key = key) = none

/-- Whether a position is not within an entry. -/
def Between (position : Nat) (history : History) : Prop :=
  ∀ entry ∈ history, entry.position ≤ position → entry.position + entry.events.length - 1 ≤ position

/-- What a page has of `history`. The events that it does not have were superseded in `durable`. -/
def Page.Shows (page : Page) (history durable : History) : Prop :=
  page.log = (upto page.position history.log).filter (·.2 ∉ page.expired) ∧
  (∀ event ∈ history.log, event.2 ∈ page.expired → event ∈ durable.log ∧ ¬ durable.log.isCurrent event.1 event.2) ∧
  (page.isCurrent → Keeps (upto page.position history.log) page.log ∧ Between page.position history)

/-- The pages show one valid history. `durable` is a beginning of it. -/
def Consistent (code : String → Component) (pages : Page → Prop) : Prop :=
  ∃ history durable, Valid code history ∧ durable <+: history ∧ ∀ page, pages page → page.Shows history durable

/-- An app of a process computes its batches from what this process has. While another process has the log, this can be of no
valid history. Then a batch with events can be any, and it does not become durable. -/
def Batch.FromApp (code : String → Component) (pages : Page → Prop) (batch : Batch) : Prop :=
  batch.events = [] ∨ Consistent code pages → ∃ page next value, batch.Computed code pages page next value

/-! ## Files -/

/-- A batch and the position of its first event. Without one, it is the position after those that it depends on. -/
structure Ordered where
  (position : Nat) (batch : Batch)

def Ordered.entry (ordered : Ordered) : Entry := ⟨ordered.position, ordered.batch.transaction, ordered.batch.events⟩
def Ordered.last (ordered : Ordered) : Nat := ordered.position + ordered.batch.events.length - 1
def historyOf (batches : List Ordered) : History := batches.map (·.entry)

/-- The file of a write or an opening, with the name `first`. `process` is the sender, which the storage does not know. -/
structure File where
  (first last : Nat) (batches : List Ordered) (process : Nat)

def File.isOpening (file : File) : Prop := file.first = file.last ∧ file.batches = []

/-- The events up to the position `last` that a compaction keeps, in `count` files with the names from `start` on. -/
structure Compaction where
  (start last count : Nat) (log : Log)

deriving instance DecidableEq for Batch, Ordered, File, Compaction

/-- The files in the storage: those of writes and openings, and those of compactions with their numbers. -/
structure Files where
  (writes : List File := []) (parts : List (Compaction × Nat) := [])

/-- Whether every file of a compaction is there. Without a compaction, the log begins empty. -/
def Files.Complete (files : Files) (c : Compaction) : Prop :=
  c = ⟨0, 0, 0, []⟩ ∨ 0 < c.count ∧ ∀ index < c.count, (c, index) ∈ files.parts

/-- What a process reads that opens the log: the last complete compaction, and the writes after it by their names. -/
structure Files.Read (files : Files) (c : Compaction) (writes : List File) : Prop where
  isComplete : files.Complete c
  isLast : ∀ other, files.Complete other → other.start ≤ c.start
  isAfter : ∀ file, file ∈ writes ↔ file ∈ files.writes ∧ c.last < file.first
  inOrder : writes.Pairwise (·.first < ·.first)

/-- The name of the file that follows. -/
def Files.next (files : Files) : Nat := (files.writes.map (·.last) ++ files.parts.map (·.1.last)).foldl max 0 + 1

/-! ## Processes -/

structure Process where
  /-- The durable events that are kept, up to the position `durable`. -/
  (log : Log) (durable : Nat)
  /-- The batches that are not durable, and the last position that is taken. -/
  (pending : List Ordered) (position : Nat)
  /-- The position up to which events can be missing. -/
  compacted : Nat
  /-- The names of files that a compaction can delete. -/
  names : List Nat
  write : Option File := none
  /-- The names that the next compaction has reserved: the one before the first, and the last. -/
  reserved : Option (Nat × Nat) := none
  running : Option Compaction := none
  /-- What the process has read and ordered. It leaves the process when it is durable. -/
  (pages : List Page := []) (replies : List Ordered := [])

def batchesOf (files : List File) : List Ordered := files.flatMap (·.batches)

/-- All events that a process has. -/
def Process.events (process : Process) : Log := process.log ++ (historyOf process.pending).log

/-- Whether nothing has changed that a batch depends on. A batch from before the last compaction is computed again. -/
def Process.accepts (process : Process) (batch : Batch) : Prop := process.compacted ≤ batch.after ∧
  ∀ event ∈ process.events, batch.after < event.2 → ¬ batch.Conflicts event.1.key

/-- Orders a batch. One without events takes no position. -/
def Process.append (process : Process) (batch : Batch) : Process :=
  let ordered := ⟨process.position + 1, batch⟩
  { process with
    pending := if batch.events = [] then process.pending else process.pending ++ [ordered]
    position := process.position + batch.events.length
    replies := ordered :: process.replies }

/-- The file of a write has the first batches that are not durable, and reserves the positions up to `last`. -/
def Process.file (process : Process) (id count last : Nat) : File :=
  ⟨process.durable + 1, last, process.pending.take count, id⟩

/-- The file of the write is stored. -/
def Process.created (process : Process) (file : File) : Process := { process with
  log := process.log ++ (historyOf file.batches).log
  durable := file.last
  pending := process.pending.drop file.batches.length
  names := file.first :: process.names
  write := none }

/-- Forgets what a compaction does not keep. -/
def Process.compact (process : Process) (c : Compaction) : Process := { process with
  log := c.log ++ process.log.filter (c.last < ·.2)
  compacted := c.last
  names := (List.range c.count).map (c.start + ·) ++ process.names
  running := some c }

/-! ## The system -/

structure State where
  files : Files := {}
  /-- What was sent to the storage: the files to create, and the names to delete. -/
  (requests : Files := {}) (deletions : List Nat := [])
  /-- What the storage has confirmed. -/
  stored : Files := {}
  /-- What was sent to hosts and by them. -/
  (pages : List Page := []) (batches : List Batch := []) (replies : List Ordered := [])
  processes : Nat → Option Process := fun _ => none
  /-- The files of writes and openings that were created with the next name, in this order. Neither the storage nor a process
  has this list: the theorems compare what they have with it. -/
  chain : List File := []

def lastOf (files : List File) : Nat := (files.getLast?.map (·.last)).getD 0

def State.set (s : State) (id : Nat) (process : Process) : State :=
  { s with processes := fun other => if other = id then some process else s.processes other }

/-- All durable transactions. -/
def State.history (s : State) : History := historyOf (batchesOf s.chain)

/-- Whether a process can receive a batch: from another host, or from an app of its own. -/
def State.has (s : State) (code : String → Component) (process : Process) (batch : Batch) : Prop :=
  batch ∈ s.batches ∨ batch.FromApp code (· ∈ process.pages)

inductive Step (code : String → Component) (s : State) : State → Prop
  /-- A process reads the files, and requests to create one with the next name. -/
  | opening (id file) : file = ⟨s.files.next, s.files.next, [], id⟩ →
      Step code s { s with requests := { s.requests with writes := file :: s.requests.writes } }
  /-- The file of the opening is created and still the last one. The process has the log. -/
  | opened (id name c writes) : s.processes id = none → ⟨name, name, [], id⟩ ∈ s.stored.writes → s.files.next = name + 1 →
      s.files.Read c writes → Step code s (s.set id {
        log := c.log ++ (historyOf (batchesOf writes)).log, durable := name, pending := [], position := name, compacted := c.last
        names := (s.files.writes.filter fun file => ¬ (file.first = file.last ∧ file.batches = [])).map (·.first) ++
          s.files.parts.map fun (c, index) => c.start + index })
  /-- A request to create a file arrives, and the name does not exist. -/
  | create (file) : file ∈ s.requests.writes → (∀ other ∈ s.files.writes, other.first ≠ file.first) →
      Step code s { s with
        files := { s.files with writes := s.files.writes ++ [file] }
        stored := { s.stored with writes := file :: s.stored.writes }
        chain := if file.first = lastOf s.chain + 1 then s.chain ++ [file] else s.chain }
  /-- A file of a compaction arrives. -/
  | put (part) : part ∈ s.requests.parts → Step code s { s with
        files := { s.files with parts := part :: s.files.parts }
        stored := { s.stored with parts := part :: s.stored.parts } }
  /-- A request to delete a file arrives. -/
  | delete (name) : name ∈ s.deletions → Step code s { s with files := {
        writes := s.files.writes.filter (·.first ≠ name)
        parts := s.files.parts.filter fun (c, index) => c.start + index ≠ name } }
  /-- The storage answers that it has created the file. -/
  | created (id process file) : s.processes id = some process → process.write = some file → file ∈ s.stored.writes →
      Step code s (s.set id (process.created file))
  /-- The storage answers that the name exists, and the file is not an opening: then it is that of the process. -/
  | exists (id process file other) : s.processes id = some process → process.write = some file → other ∈ s.files.writes →
      other.first = file.first → ¬ other.isOpening → Step code s (s.set id (process.created file))
  | write (id process count file) : s.processes id = some process → process.write = none →
      0 < count → process.pending ≠ [] →
      file = process.file id count (((process.pending.take count).getLast?.map (·.last)).getD 0) →
      Step code s { s.set id { process with write := some file } with
        requests := { s.requests with writes := file :: s.requests.writes } }
  /-- A write with every event, or with none, reserves the names of a compaction. -/
  | reserve (id process start last file) : s.processes id = some process → process.write = none →
      process.reserved = none → process.durable < start → process.position ≤ start → start < last →
      file = process.file id process.pending.length last →
      Step code s { s.set id { process with write := some file, position := last, reserved := some (start, last) } with
        requests := { s.requests with writes := file :: s.requests.writes } }
  /-- The reserved names are durable. The process forgets what has expired, and sends the files. Nothing expires that is current,
  or that an event after `last` has superseded. -/
  | compact (id process c) : s.processes id = some process → process.running = none →
      (∃ start, process.reserved = some (start, c.last) ∧ start < c.start) → c.last ≤ process.durable → 0 < c.count →
      c.start + c.count ≤ c.last + 1 → Keeps (upto c.last process.log) c.log →
      Step code s { s.set id (process.compact c) with
        requests := { s.requests with parts := (List.range c.count).map (c, ·) ++ s.requests.parts } }
  /-- Every file of the compaction is stored. The process deletes those with smaller names. -/
  | compacted (id process c) : s.processes id = some process → process.running = some c →
      (∀ index < c.count, (c, index) ∈ s.stored.parts) → Step code s { s.set id { process with
          reserved := none, running := none, names := process.names.filter (c.start ≤ ·) } with
        deletions := process.names.filter (· < c.start) ++ s.deletions }
  | read (id process page) : s.processes id = some process → page.position ≤ process.position →
      page.log = upto page.position process.events → (page.isCurrent → page.position = process.position) →
      Step code s (s.set id { process with pages := page :: process.pages })
  /-- A process answers a host when all that the page depends on is durable. -/
  | page (id process page) : s.processes id = some process → page ∈ process.pages →
      page.position ≤ process.durable → Step code s { s with pages := page :: s.pages }
  | compute (batch page next value) : batch.Computed code (· ∈ s.pages) page next value →
      Step code s { s with batches := batch :: s.batches }
  /-- A batch of a host arrives. An app of the log host reads and appends before the events are durable. -/
  | append (id process batch) : s.processes id = some process → s.has code process batch → process.accepts batch →
      Step code s (s.set id (process.append batch))
  /-- A batch arrives again, and the process still has one of its events. -/
  | repeat (id process ordered) : s.processes id = some process →
      ordered ∈ process.pending ∨ ordered ∈ batchesOf s.chain ∧ (∃ event ∈ (historyOf [ordered]).log, event ∈ process.log) →
      Step code s (s.set id { process with replies := ordered :: process.replies })
  /-- A process acknowledges a batch when it is durable and, for one without events, all that it depends on. -/
  | reply (id process ordered) : s.processes id = some process → ordered ∈ process.replies →
      ordered.last ≤ process.durable → (ordered.batch.events = [] → ordered.batch.last ≤ ordered.last) →
      Step code s { s with replies := ordered :: s.replies }

inductive Reachable (code : String → Component) : State → Prop
  | start : Reachable code {}
  | step (s s') : Reachable code s → Step code s s' → Reachable code s'

/-! ## The theorems -/

/-- The protocol refines the specification: each step leaves the history as it is, or continues it validly. -/
def Refines (code : String → Component) : Prop := ∀ s s', Reachable code s → Step code s s' →
  Valid code s.history ∧ s.history <+: s'.history ∧ Valid code s'.history

/-- What the storage has is enough: a process that opens the log finds every current event, and no other value of a key. -/
def Readable (code : String → Component) : Prop := ∀ s, Reachable code s →
  (∃ c writes, s.files.Read c writes) ∧ ∀ c writes, s.files.Read c writes →
    Keeps s.history.log (c.log ++ (historyOf (batchesOf writes)).log)

/-- What has left a process remains: a page has the values of the history at its position, or the events up to it except those
that are not current, and an acknowledged transaction has run in the history. -/
def Durable (code : String → Component) : Prop := ∀ s, Reachable code s →
  (∀ page ∈ s.pages, if page.isCurrent then Keeps (upto page.position s.history.log) page.log else
    page.log = (upto page.position s.history.log).filter (·.2 ∉ page.expired) ∧
      ∀ event ∈ s.history.log, event.2 ∈ page.expired → ¬ s.history.log.isCurrent event.1 event.2) ∧
  ∀ ordered ∈ s.replies, ordered ∈ batchesOf s.chain ∨
    ordered.batch.events = [] ∧ ordered.batch.transaction.run code (upto ordered.last s.history.log) = []

end Locket.Protocol
