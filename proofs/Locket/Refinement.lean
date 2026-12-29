import Locket.Consequences
import Locket.Protocol

/-!
# The protocol refines the specification

The files of the storage form a chain: each begins after the last position of the one before it. Only a process whose files are
the whole chain can continue it, and its log is valid. Every other process requests a name that exists.
-/

namespace Locket.Protocol

/-! ## Invariants -/

/-- The batches have events, and their positions follow `last` and one another. -/
def Follows : Nat → List Ordered → Prop
  | _, [] => True
  | last, ordered :: rest => ordered.position = last + 1 ∧ ordered.batch.events ≠ [] ∧ Follows ordered.last rest

def endOf (last : Nat) (batches : List Ordered) : Nat := (batches.getLast?.map (·.last)).getD last

/-- The file is an opening or a write that begins after `last`. -/
def File.Continues (file : File) (last : Nat) : Prop := file.first = last + 1 ∧ (file.isOpening ∨
  file.batches ≠ [] ∧ Follows last file.batches ∧ file.last = endOf last file.batches)

/-- A write follows a file of the same process. -/
def Chain (files : List File) : Prop := ∀ before file after, files = before ++ file :: after →
  file.Continues (lastOf before) ∧ (¬ file.isOpening → ∃ last ∈ before.getLast?, last.process = file.process)

/-- Whether a process has read or written every file. It may not know that its last write is stored. -/
def Process.IsCurrent (process : Process) (files : List File) : Prop :=
  files = process.files ∨ ∃ file, process.write = some file ∧ ¬ file.isOpening ∧ files = process.files ++ [file]

structure Process.Invariant (code : String → Component) (s : State) (id : Nat) (process : Process) : Prop where
  files : process.files <+: s.files
  pending : Follows process.durable process.pending
  write : ∀ file, process.write = some file → file ∈ s.requests ∧ file.process = id ∧ file.Continues process.durable ∧
    (file.isOpening → process.pending = []) ∧ file.batches <+: process.pending
  /-- After its opening, the last file that a process knows is its own. -/
  last : (∀ file, process.write = some file → ¬ file.isOpening) → ∃ last ∈ process.files.getLast?, last.process = id
  /-- Of its writes, a process does not know that the last one is stored. -/
  unknown : ∀ file ∈ s.files.drop process.files.length, file.process = id → ¬ file.isOpening → process.write = some file
  valid : process.IsCurrent s.files → Valid code process.log

structure Invariant (code : String → Component) (s : State) : Prop where
  chain : Chain s.files
  valid : Valid code s.log
  requests : ∀ file ∈ s.requests, (∃ other ∈ s.files, other.first = file.first) ∨
    file.Continues (lastOf s.files) ∧ Valid code (s.log ++ file.batches.map (·.entry)) ∧
      (¬ file.isOpening → ∃ process, s.processes file.process = some process ∧ process.write = some file)
  senders : ∀ file ∈ s.requests ++ s.files, s.processes file.process ≠ none
  processes : ∀ id process, s.processes id = some process → process.Invariant code s id
  pages : ∀ page ∈ s.pages, page.position ≤ lastOf s.files ∧ page.log = upto page.position s.log ∧
    (page.isCurrent → ∀ ordered ∈ batchesOf s.files, ordered.position ≤ page.position → ordered.last ≤ page.position)
  batches : ∀ batch ∈ s.batches, ∃ page value, batch.Computed code (· ∈ s.pages) page value
  replies : ∀ reply ∈ s.replies, ⟨reply.position, reply.batch⟩ ∈ batchesOf s.files ∨
    reply.position ≤ lastOf s.files ∧ reply.batch.events = [] ∧
      reply.batch.transaction.run code (upto reply.position s.log) = []

end Locket.Protocol
