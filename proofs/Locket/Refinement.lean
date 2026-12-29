import Locket.Stable

/-!
# The protocol refines the specification

The files of the storage form a chain: each begins after the last position of the one before it. Only a process whose files are
the whole chain can continue it, and its log is valid. Every other process requests a name that exists.
-/

namespace Locket.Protocol

variable {code : String → Component} {s : State} {id : Nat} {process : Process}

/-! ## Invariants -/

/-- Whether a position is not within an entry. -/
def Between (position : Nat) (log : Log) : Prop :=
  ∀ entry ∈ log, entry.position ≤ position → entry.position + entry.events.length - 1 ≤ position

/-- Whether a page is a beginning of a log. -/
def Page.Shows (page : Page) (log : Log) : Prop :=
  page.log.events = log.events.filter (·.2 ≤ page.position) ∧ (page.isCurrent → Between page.position log)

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
  pages : ∀ page ∈ s.pages, page.position ≤ lastOf s.files ∧ page.Shows s.log
  batches : ∀ batch ∈ s.batches, ∃ page value, batch.Computed code (· ∈ s.pages) page value
  replies : ∀ reply ∈ s.replies, ⟨reply.position, reply.batch⟩ ∈ batchesOf s.files ∨
    reply.position ≤ lastOf s.files ∧ reply.batch.events = [] ∧
      reply.batch.transaction.run code (upto reply.position s.log) = []

/-! ## The log up to a position -/

theorem take_zipIdx (position start : Nat) (events : List Event) :
    (events.take (position + 1 - start)).zipIdx start = (events.zipIdx start).filter (·.2 ≤ position) := by
  induction events generalizing start with
  | nil => simp
  | cons event events ih =>
    by_cases less : start ≤ position
    · have : position + 1 - start = (position + 1 - (start + 1)) + 1 := by omega
      rw [this, List.take_succ_cons, List.zipIdx_cons, List.zipIdx_cons, List.filter_cons_of_pos (by simpa using less), ih]
    · have : position + 1 - start = 0 := by omega
      rw [this, List.take_zero, List.zipIdx_nil, eq_comm, List.filter_eq_nil_iff]
      intro event member
      have := (List.mem_zipIdx (x := event.1) (i := event.2) member).1
      simp; omega

theorem events_upto (position : Nat) (log : Log) : (upto position log).events = log.events.filter (·.2 ≤ position) := by
  simp only [upto, Log.events, List.flatMap_map, List.filter_flatMap, take_zipIdx]

/-- The events up to a position are followed by the others. -/
theorem split_at {log : Log} (sorted : log.Sorted) (position : Nat) :
    log.events = log.events.filter (·.2 ≤ position) ++ log.events.filter (position < ·.2) := by
  unfold Log.Sorted at sorted
  generalize log.events = events at sorted
  induction events with
  | nil => rfl
  | cons event events ih =>
    rw [List.pairwise_cons] at sorted
    by_cases less : event.2 ≤ position
    · simp [less, Nat.not_lt.2 less, ← ih sorted.2]
    · have : (events.filter (·.2 ≤ position)) = [] := by
        rw [List.filter_eq_nil_iff]
        intro other member; have := sorted.1 other member; simp; omega
      have all : events.filter (position < ·.2) = events := by
        rw [List.filter_eq_self]
        intro other member; have := sorted.1 other member; simp; omega
      simp [less, Nat.lt_of_not_le less, this, all]

/-- A position that is not within an entry divides the entries. -/
theorem split_entries {log : Log} (valid : Valid code log) {position : Nat} (between : Between position log) :
    ∃ before after, log = before ++ after ∧ before.events = log.events.filter (·.2 ≤ position) := by
  induction log using append_induction with
  | nil => exact ⟨[], [], rfl, rfl⟩
  | append log entry ih =>
    obtain ⟨valid, _, last⟩ := valid_append.1 valid
    by_cases less : entry.position ≤ position
    · refine ⟨log ++ [entry], [], by simp, ?_⟩
      rw [eq_comm, List.filter_eq_self]
      intro event member
      rw [events_append, List.mem_append] at member
      have := between entry (by simp) less
      rcases member with member | member
      · have := last event member; simp; omega
      · have := List.mem_zipIdx (x := event.1) (i := event.2) member; simp; omega
    · obtain ⟨before, after, equal, same⟩ := ih valid fun entry member => between entry (by simp [member])
      refine ⟨before, after ++ [entry], by simp [equal], ?_⟩
      rw [events_append, List.filter_append, same, eq_comm]
      have : (entry.events.zipIdx entry.position).filter (·.2 ≤ position) = [] := by
        rw [List.filter_eq_nil_iff]
        intro event member; have := (List.mem_zipIdx (x := event.1) (i := event.2) member).1; simp; omega
      rw [this, List.append_nil]

/-- A batch publishes what its transaction publishes after `log`, if its pages are beginnings of it and nothing conflicts. -/
theorem computed_run {log : Log} {pages : Page → Prop} {batch : Batch} {page : Page} {value : Key → Option Value}
    (valid : Valid code log) (computed : batch.Computed code pages page value)
    (shows : ∀ page, pages page → page.position ≤ batch.last → page.Shows log)
    (quiet : ∀ event ∈ log.events, batch.after < event.2 → ¬ batch.Conflicts event.1.key) :
    batch.transaction.run code log = batch.events := by
  have quiet : ∀ position, batch.after ≤ position → ∀ event ∈ log.events.filter (position < ·.2), ¬ batch.Conflicts event.1.key := by
    intro position less event member
    simp only [List.mem_filter, decide_eq_true_eq] at member
    exact quiet event member.1 (by omega)
  obtain ⟨known, less, last⟩ := computed.fromPage
  have ⟨same, between⟩ := shows page known last
  refine stable computed valid (same ▸ split_at (sorted valid) page.position) (quiet _ less) (fun key read => ?_) fun current => ?_
  · obtain ⟨other, known, less, last, value⟩ := computed.fromPages key read
    rw [value]
    refine value_split ((shows other known last).1 ▸ split_at (sorted valid) other.position) fun event member same => ?_
    exact quiet _ less event member (.inl (same ▸ read))
  · obtain ⟨before, after, equal, events⟩ := split_entries valid (between current)
    exact ⟨before, after, equal, events.trans same.symm⟩

/-! ## The positions of batches and files -/

theorem endOf_append (last : Nat) (a b : List Ordered) : endOf last (a ++ b) = endOf (endOf last a) b := by
  unfold endOf
  cases b using append_induction with
  | nil => simp
  | append b o => simp [← List.append_assoc]

theorem follows_append {last : Nat} {a b : List Ordered} : Follows last (a ++ b) ↔ Follows last a ∧ Follows (endOf last a) b := by
  induction a generalizing last with
  | nil => simp [Follows, endOf]
  | cons o a ih =>
    have : endOf last (o :: a) = endOf o.last a := by
      have := endOf_append last [o] a
      simpa [endOf] using this
    simp only [List.cons_append, Follows, ih, this, and_assoc]

theorem follows_bounds {last : Nat} {batches : List Ordered} (follows : Follows last batches) :
    last ≤ endOf last batches ∧ ∀ o ∈ batches, last < o.position ∧ o.position ≤ o.last ∧ o.last ≤ endOf last batches := by
  induction batches generalizing last with
  | nil => simp [endOf]
  | cons o batches ih =>
    obtain ⟨start, nonempty, follows⟩ := follows
    have := ih follows
    have equal : endOf last (o :: batches) = endOf o.last batches := by
      have := endOf_append last [o] batches
      simpa [endOf] using this
    have length := List.length_pos_iff.2 nonempty
    have : o.position ≤ o.last := by unfold Ordered.last; omega
    rw [equal]
    refine ⟨by omega, fun other member => ?_⟩
    rcases List.mem_cons.1 member with rfl | member
    · omega
    · have := (ih follows).2 other member; omega

theorem mem_events {batches : List Ordered} {event : Event × Nat} (member : event ∈ Log.events (batches.map (·.entry))) :
    ∃ o ∈ batches, o.position ≤ event.2 ∧ event.2 ≤ o.last := by
  simp only [Log.events, List.mem_flatMap, List.mem_map] at member
  obtain ⟨_, ⟨o, held, rfl⟩, member⟩ := member
  have := List.mem_zipIdx (x := event.1) (i := event.2) member
  refine ⟨o, held, this.1, ?_⟩
  have := this.2.1
  simp only [Ordered.entry] at this
  unfold Ordered.last; omega

theorem batchesOf_append (a b : List File) : batchesOf (a ++ b) = batchesOf a ++ batchesOf b := by simp [batchesOf]
theorem lastOf_append (files : List File) (file : File) : lastOf (files ++ [file]) = file.last := by simp [lastOf]

theorem chain_prefix {a b : List File} (chain : Chain (a ++ b)) : Chain a := by
  intro before file after equal
  exact chain before file (after ++ b) (by simp [equal])

theorem chain_append {files : List File} {file : File} : Chain (files ++ [file]) ↔ Chain files ∧
    file.Continues (lastOf files) ∧ (¬ file.isOpening → ∃ last ∈ files.getLast?, last.process = file.process) := by
  refine ⟨fun chain => ⟨chain_prefix chain, chain files file [] rfl⟩, fun ⟨chain, last⟩ before other after equal => ?_⟩
  cases after using append_induction with
  | nil => obtain ⟨rfl, h⟩ := List.append_inj' equal rfl; cases h; exact last
  | append after final =>
    rw [← List.cons_append, ← List.append_assoc] at equal
    exact chain before other after (List.append_inj' equal rfl).1

theorem continues_bounds {file : File} {last : Nat} (continues : file.Continues last) :
    last < file.first ∧ file.first ≤ file.last ∧ ∀ o ∈ file.batches, last < o.position ∧ o.position ≤ o.last ∧ o.last ≤ file.last := by
  obtain ⟨start, opening | ⟨nonempty, follows, equal⟩⟩ := continues
  · simp [opening.2, ← opening.1, start]
  · obtain ⟨o, member⟩ := List.exists_mem_of_ne_nil _ nonempty
    have := follows_bounds follows
    have := this.2 o member
    rw [equal]
    exact ⟨by omega, by omega, (follows_bounds follows).2⟩

theorem chain_bounds {files : List File} (chain : Chain files) : (∀ file ∈ files, file.first ≤ file.last ∧ file.last ≤ lastOf files) ∧
    ∀ o ∈ batchesOf files, o.position ≤ o.last ∧ o.last ≤ lastOf files := by
  induction files using append_induction with
  | nil => simp [batchesOf]
  | append files file ih =>
    obtain ⟨chain, continues, _⟩ := chain_append.1 chain
    have := ih chain
    have bounds := continues_bounds continues
    rw [lastOf_append]
    constructor
    · intro other member
      rcases List.mem_append.1 member with member | member
      · have := this.1 other member; omega
      · cases List.mem_singleton.1 member; omega
    · intro o member
      rw [batchesOf_append, List.mem_append] at member
      rcases member with member | member
      · have := this.2 o member; omega
      · have := bounds.2.2 o (by simpa [batchesOf] using member); omega

/-- The files after the first ones have later positions. -/
theorem chain_after {files rest : List File} (chain : Chain (files ++ rest)) :
    (∀ file ∈ rest, lastOf files < file.first) ∧ (∀ o ∈ batchesOf rest, lastOf files < o.position) ∧
      lastOf files ≤ lastOf (files ++ rest) := by
  induction rest using append_induction with
  | nil => simp [batchesOf]
  | append rest file ih =>
    rw [← List.append_assoc] at chain ⊢
    obtain ⟨chain, continues, _⟩ := chain_append.1 chain
    obtain ⟨first, later, less⟩ := ih chain
    have bounds := continues_bounds continues
    rw [lastOf_append]
    refine ⟨fun other member => ?_, fun o member => ?_, by omega⟩
    · rcases List.mem_append.1 member with member | member
      · exact first other member
      · cases List.mem_singleton.1 member; omega
    · rw [batchesOf_append, List.mem_append] at member
      rcases member with member | member
      · exact later o member
      · have := bounds.2.2 o (by simpa [batchesOf] using member); omega

/-- The file with the next name is the next file. -/
theorem chain_next {files all : List File} (chain : Chain all) (known : files <+: all) {file : File} (member : file ∈ all)
    (name : file.first = lastOf files + 1) : ∃ rest, all = files ++ file :: rest := by
  obtain ⟨rest, rfl⟩ := known
  cases rest with
  | nil => have := (chain_bounds chain).1 file member; rw [List.append_nil] at *; omega
  | cons next rest =>
    refine ⟨rest, ?_⟩
    rcases List.mem_append.1 member with member | member
    · have := (chain_bounds (chain_prefix chain)).1 file member; omega
    · rcases List.mem_cons.1 member with rfl | member
      · rfl
      · have equal : files ++ next :: rest = (files ++ [next]) ++ rest := by simp
        rw [equal] at chain
        have := (chain_after chain).1 file member
        rw [lastOf_append] at this
        have := (continues_bounds (chain_append.1 (chain_prefix chain)).2.1); omega

/-- Without a file with the next name, there is no other file. -/
theorem chain_all {files all : List File} (chain : Chain all) (known : files <+: all)
    (free : ∀ file ∈ all, file.first ≠ lastOf files + 1) : all = files := by
  obtain ⟨rest, rfl⟩ := known
  cases rest with
  | nil => simp
  | cons next rest => exact absurd (chain files next rest rfl).1.1 (free next (by simp))

/-! ## The log of a process and that of the storage -/

theorem entries_append (a b : List Ordered) :
    Log.events ((a ++ b).map (·.entry)) = Log.events (a.map (·.entry)) ++ Log.events (b.map (·.entry)) := by simp [Log.events]

/-- Later batches do not change the log up to a position. -/
theorem shows_append {page : Page} {batches later : List Ordered} (after : ∀ o ∈ later, page.position < o.position) :
    page.Shows ((batches ++ later).map (·.entry)) ↔ page.Shows (batches.map (·.entry)) := by
  have : (Log.events (later.map (·.entry))).filter (·.2 ≤ page.position) = [] := by
    rw [List.filter_eq_nil_iff]
    intro event member
    obtain ⟨o, held, less, _⟩ := mem_events member
    have := after o held; simp; omega
  unfold Page.Shows
  rw [entries_append, List.filter_append, this, List.append_nil]
  refine and_congr_right fun _ => imp_congr_right fun _ => ?_
  simp only [Between, List.map_append, List.mem_append, List.mem_map]
  refine ⟨fun h entry member => h entry (.inl member), fun h entry member => ?_⟩
  rcases member with member | ⟨o, member, rfl⟩
  · exact h entry member
  · intro less; have := after o member; simp only [Ordered.entry] at less; omega

theorem Process.shows {page : Page} : process.pages page ↔ page.position ≤ process.position ∧
    page.log = upto page.position process.log ∧ page.Shows process.log := by
  unfold Process.pages Page.Shows Process.isBetween Between Process.log Process.batches
  constructor
  · rintro ⟨less, same, between⟩
    refine ⟨less, same, same ▸ events_upto .., fun current entry member => ?_⟩
    obtain ⟨o, held, rfl⟩ := List.mem_map.1 member
    exact between current o held
  · rintro ⟨less, same, _, between⟩
    exact ⟨less, same, fun current o member => between current o.entry (List.mem_map.2 ⟨o, member, rfl⟩)⟩

/-- Up to what is durable, the log of a process is that of the storage. -/
theorem Process.Invariant.durable_shows (inv : process.Invariant code s id) (chain : Chain s.files) {page : Page}
    (durable : page.position ≤ process.durable) : page.Shows process.log ↔ page.Shows s.log := by
  obtain ⟨rest, files⟩ := inv.files
  have after := chain_after (files ▸ chain)
  unfold Process.log Process.batches State.log
  rw [← files, batchesOf_append, shows_append, shows_append]
  · intro o member; exact Nat.lt_of_le_of_lt durable (after.2.1 o member)
  · intro o member; exact Nat.lt_of_le_of_lt durable ((follows_bounds inv.pending).2 o member).1

/-- The log of a process whose files are the whole chain continues that of the storage. -/
theorem Process.Invariant.current (inv : process.Invariant code s id) (current : process.IsCurrent s.files) :
    ∃ rest, process.batches = batchesOf s.files ++ rest ∧ ∀ o ∈ rest, lastOf s.files < o.position := by
  rcases current with files | ⟨file, write, opening, files⟩
  · exact ⟨process.pending, by rw [files]; rfl, fun o member => files ▸ ((follows_bounds inv.pending).2 o member).1⟩
  · obtain ⟨_, _, continues, _, rest, pending⟩ := inv.write file write
    refine ⟨rest, by simp [Process.batches, files, ← pending, batchesOf], fun o member => ?_⟩
    have follows := inv.pending
    rw [← pending, follows_append] at follows
    rw [files, lastOf_append, (continues.2.resolve_left opening).2.2]
    exact ((follows_bounds follows.2).2 o member).1

/-- A process can create a file with the next name only if its files are the whole chain. -/
theorem Process.Invariant.free (inv : process.Invariant code s id) (chain : Chain s.files) :
    (∃ file ∈ s.files, file.first = process.durable + 1) ∨ s.files = process.files := by
  by_cases taken : ∃ file ∈ s.files, file.first = process.durable + 1
  · exact .inl taken
  · exact .inr (chain_all chain inv.files fun file member same => taken ⟨file, member, same⟩)

/-! ## Steps -/

theorem Process.Invariant.mono {s' : State} (inv : process.Invariant code s id) (files : s'.files = s.files)
    (requests : ∀ file ∈ s.requests, file ∈ s'.requests) : process.Invariant code s' id := by
  refine ⟨files ▸ inv.files, inv.pending, fun file write => ?_, inv.last, files ▸ inv.unknown, files ▸ inv.valid⟩
  have ⟨sent, rest⟩ := inv.write file write
  exact ⟨requests file sent, rest⟩

/-- A process changes, and does not forget a write whose name is free. -/
theorem Invariant.set (inv : Invariant code s) (process' : process.Invariant code s id)
    (write : ∀ old file, s.processes id = some old → old.write = some file →
      process.write = some file ∨ ∃ other ∈ s.files, other.first = file.first) : Invariant code (s.set id process) := by
  refine ⟨inv.chain, inv.valid, fun file sent => ?_, fun file member => ?_, fun other p h => ?_, inv.pages, inv.batches, inv.replies⟩
  · rcases inv.requests file sent with taken | ⟨continues, valid, sender⟩
    · exact .inl taken
    · by_cases taken : ∃ other ∈ s.files, other.first = file.first
      · exact .inl taken
      · refine .inr ⟨continues, valid, fun opening => ?_⟩
        obtain ⟨old, held, write'⟩ := sender opening
        by_cases same : file.process = id
        · exact ⟨process, by simp [State.set, same], (write old file (same ▸ held) write').resolve_right taken⟩
        · exact ⟨old, by simp [State.set, same, held], write'⟩
  · simp only [State.set]
    split
    · simp
    · exact inv.senders file member
  · simp only [State.set] at h
    split at h
    · cases h; subst_vars; exact process'.mono rfl fun _ h => h
    · exact (inv.processes other p h).mono rfl fun _ h => h

/-- A process requests to create a file. -/
theorem Invariant.send (inv : Invariant code s) {file : File} (sender : file.process = id) (write : process.write = some file)
    (old : ∀ old, s.processes id = some old → old.write = none)
    (process' : process.Invariant code { s with requests := file :: s.requests } id)
    (request : (∃ other ∈ s.files, other.first = file.first) ∨
      file.Continues (lastOf s.files) ∧ Valid code (s.log ++ file.batches.map (·.entry))) :
    Invariant code { s.set id process with requests := file :: s.requests } := by
  have set : ∀ other p, (if other = id then some process else s.processes other) = some p →
      other = id ∧ process = p ∨ s.processes other = some p := by grind
  refine ⟨inv.chain, inv.valid, fun other sent => ?_, fun other member => ?_, fun other p h => ?_, inv.pages, inv.batches, inv.replies⟩
  · rcases List.mem_cons.1 sent with rfl | sent
    · exact request.imp_right fun ⟨continues, valid⟩ => ⟨continues, valid, fun _ => ⟨process, by simp [State.set, sender], write⟩⟩
    · refine (inv.requests other sent).imp_right fun ⟨continues, valid, sender'⟩ => ⟨continues, valid, fun opening => ?_⟩
      obtain ⟨p, held, write'⟩ := sender' opening
      refine ⟨p, ?_, write'⟩
      have : other.process ≠ id := fun same => by have := old p (same ▸ held); simp [write'] at this
      simp [State.set, this, held]
  · simp only [State.set]
    split
    · simp
    · rename_i different
      simp only [List.cons_append, List.mem_cons] at member
      rcases member with rfl | member
      · exact absurd sender different
      · exact inv.senders other member
  · rcases set other p h with ⟨rfl, rfl⟩ | held
    · exact process'.mono rfl fun _ h => h
    · exact (inv.processes other p held).mono rfl fun _ h => List.mem_cons_of_mem _ h

/-- The storage creates a file. -/
theorem Invariant.store (inv : Invariant code s) {file : File} (sent : file ∈ s.requests)
    (free : ∀ other ∈ s.files, other.first ≠ file.first) : Invariant code { s with files := s.files ++ [file] } := by
  obtain ⟨continues, valid, sender⟩ := (inv.requests file sent).resolve_left fun ⟨other, member, same⟩ => free other member same
  have bounds := continues_bounds continues
  have log : State.log { s with files := s.files ++ [file] } = s.log ++ file.batches.map (·.entry) := by
    simp [State.log, batchesOf]
  have shows : ∀ page : Page, page.position ≤ lastOf s.files → page.Shows s.log →
      page.Shows (State.log { s with files := s.files ++ [file] }) := fun page less shows => by
    rw [log, State.log, ← List.map_append, shows_append fun o member => by have := bounds.2.2 o member; omega]
    exact shows
  constructor
  · refine chain_append.2 ⟨inv.chain, continues, fun opening => ?_⟩
    obtain ⟨process, held, write⟩ := sender opening
    have inv' := inv.processes _ process held
    have start := (inv'.write file write).2.2.1.1
    have files := (inv'.free inv.chain).resolve_left fun ⟨other, member, same⟩ => free other member (same.trans start.symm)
    rw [files]
    exact inv'.last fun other write' => by rw [write] at write'; cases write'; exact opening
  · rw [log]; exact valid
  · intro other sent
    by_cases same : other.first = file.first
    · exact .inl ⟨file, by simp, same.symm⟩
    · rcases inv.requests other sent with ⟨taken, member, name⟩ | ⟨continues', _⟩
      · exact .inl ⟨taken, List.mem_append_left _ member, name⟩
      · exact absurd (continues'.1.trans continues.1.symm) same
  · intro other member
    refine inv.senders other ?_
    simp only [List.mem_append, List.mem_singleton] at member ⊢
    rcases member with member | member | rfl
    · exact .inl member
    · exact .inr member
    · exact .inl sent
  · intro id process held
    have inv' := inv.processes id process held
    refine ⟨inv'.files.trans (List.prefix_append ..), inv'.pending, inv'.write, inv'.last, fun other member same opening => ?_, ?_⟩
    · rw [List.drop_append_of_le_length inv'.files.length_le, List.mem_append] at member
      rcases member with member | member
      · exact inv'.unknown other member same opening
      · cases List.mem_singleton.1 member
        obtain ⟨process', held', write⟩ := sender opening
        rw [same, held] at held'
        cases held'; exact write
    · rintro (files | ⟨other, write, opening, files⟩)
      · have := inv'.files.length_le
        have := congrArg List.length files
        simp at this; omega
      · exact inv'.valid (.inl (List.append_inj' files rfl).1)
  · intro page member
    have ⟨less, shows'⟩ := inv.pages page member
    exact ⟨by rw [lastOf_append]; omega, shows page less shows'⟩
  · exact inv.batches
  · intro reply member
    refine (inv.replies reply member).imp (fun h => by rw [batchesOf_append]; exact List.mem_append_left _ h) fun ⟨less, empty, run⟩ => ?_
    refine ⟨by rw [lastOf_append]; omega, empty, ?_⟩
    rw [← run]
    refine run_congr ?_ _
    rw [events_upto, events_upto]
    have := (shows ⟨reply.position, upto reply.position s.log, false⟩ less ⟨events_upto .., by simp⟩).1
    rw [← this, events_upto]

/-- A process finds that its write or its opening is stored. -/
theorem Process.Invariant.created (inv : process.Invariant code s id) (chain : Chain s.files) (valid : Valid code s.log) {file : File}
    (write : process.write = some file) (stored : file ∈ s.files) : (process.created file).Invariant code s id := by
  obtain ⟨_, sender, continues, opened, more, pending⟩ := inv.write file write
  obtain ⟨rest, files⟩ := chain_next chain inv.files stored continues.1
  have files' : s.files = (process.files ++ [file]) ++ rest := by simp [files]
  have pending' : process.pending.drop file.batches.length = more := by rw [← pending]; simp
  have batches : (process.created file).batches = batchesOf (process.files ++ [file]) ++ more := by
    simp [Process.batches, Process.created, pending']
  have more_ : file.isOpening → more = [] := fun opening => by
    have := opened opening; rw [← pending] at this; exact (List.append_eq_nil_iff.1 this).2
  constructor
  · exact ⟨rest, files'.symm⟩
  · simp only [Process.created, Process.durable, lastOf_append, pending']
    by_cases opening : file.isOpening
    · rw [more_ opening]; trivial
    · have follows := inv.pending
      rw [← pending, follows_append] at follows
      rw [(continues.2.resolve_left opening).2.2]
      exact follows.2
  · intro other write'; cases write'
  · intro _; exact ⟨file, by simp [Process.created], sender⟩
  · intro other member same opening
    have other_ : other ∈ rest := by
      rw [files'] at member; simpa [Process.created] using member
    have := inv.unknown other (by rw [files]; simp [other_]) same opening
    rw [write] at this
    cases this
    have := (chain_after (files' ▸ chain)).1 file other_
    rw [lastOf_append] at this
    have := (continues_bounds continues); omega
  · rintro (whole | ⟨_, write', _⟩)
    · change s.files = process.files ++ [file] at whole
      by_cases opening : file.isOpening
      · have : (process.created file).log = s.log := by
          rw [Process.log, batches, more_ opening, List.append_nil, State.log, whole]
        rw [this]; exact valid
      · have : (process.created file).log = process.log := by
          rw [Process.log, batches, Process.log, Process.batches, ← pending]; simp [batchesOf]
        rw [this]; exact inv.valid (.inr ⟨file, write, opening, whole⟩)
    · cases write'

/-- The file with the next name is the write of the process or an opening. -/
theorem Process.Invariant.own (inv : process.Invariant code s id) (chain : Chain s.files) {file other : File}
    (write : process.write = some file) (opened : ¬ file.isOpening) (stored : other ∈ s.files) (name : other.first = file.first)
    (opening : ¬ other.isOpening) : other = file := by
  obtain ⟨rest, files⟩ := chain_next chain inv.files stored (name.trans (inv.write file write).2.2.1.1)
  obtain ⟨last, member, same⟩ := (chain _ _ _ files).2 opening
  obtain ⟨last', member', sender⟩ := inv.last fun _ write' => by rw [write] at write'; cases write'; exact opened
  cases Option.mem_unique member member'
  have := inv.unknown other (by rw [files]; simp) (same ▸ sender) opening
  rw [write] at this
  exact (Option.some.inj this).symm

/-- A process appends a batch that does not conflict with its log. -/
theorem Invariant.append (inv : Invariant code s) (held : s.processes id = some process) (isOpen : process.isOpen) {batch : Batch}
    (known : s.has code process batch) (nonempty : batch.events ≠ []) (accepts : process.accepts batch process.position) :
    (process.append batch).Invariant code s id := by
  have inv' := inv.processes id process held
  have position : ∀ o ∈ process.batches, o.last ≤ process.position := by
    intro o member
    rcases List.mem_append.1 member with member | member
    · have := (chain_bounds (chain_prefix (inv'.files.choose_spec ▸ inv.chain))).2 o member
      exact Nat.le_trans this.2 (follows_bounds inv'.pending).1
    · exact ((follows_bounds inv'.pending).2 o member).2.2
  have events : ∀ event ∈ process.log.events, event.2 ≤ process.position := by
    intro event member
    obtain ⟨o, member, _, less⟩ := mem_events member
    exact Nat.le_trans less (position o member)
  refine ⟨inv'.files, follows_append.2 ⟨inv'.pending, rfl, nonempty, trivial⟩, fun file write => ?_, inv'.last, inv'.unknown, ?_⟩
  · obtain ⟨sent, sender, continues, _, more, pending⟩ := inv'.write file write
    exact ⟨sent, sender, continues, fun opening => absurd opening (isOpen.2 file write), more ++ [⟨process.position + 1, batch⟩],
      by simp [Process.append, ← pending]⟩
  · intro current
    have valid := inv'.valid current
    have : (process.append batch).log = process.log ++ [⟨process.position + 1, batch.transaction, batch.events⟩] := by
      simp [Process.log, Process.batches, Process.append, Ordered.entry]
    rw [this, valid_append]
    refine ⟨valid, ?_, fun event member => Nat.lt_succ_of_le (events event member)⟩
    have quiet : ∀ event ∈ process.log.events, batch.after < event.2 → ¬ batch.Conflicts event.1.key :=
      fun event member less => accepts event member less (events event member)
    rcases known with sent | ⟨page, value, computed⟩
    · obtain ⟨page, value, computed⟩ := inv.batches batch sent
      refine (computed_run valid computed (fun page received _ => ?_) quiet).symm
      obtain ⟨rest, batches, later⟩ := inv'.current current
      have ⟨less, shows⟩ := inv.pages page received
      rw [Process.log, batches, shows_append fun o member => Nat.lt_of_le_of_lt less (later o member)]
      exact shows
    · exact (computed_run valid computed (fun page known _ => (Process.shows.1 known).2.2) quiet).symm

/-- An acknowledged batch without events has read what the log has up to the position of the reply. -/
theorem Invariant.reply (inv : Invariant code s) (held : s.processes id = some process) {batch : Batch} {position : Nat}
    (known : s.has code process batch) (last : batch.last ≤ position) (durable : position ≤ process.durable)
    (between : process.isBetween position) (accepts : process.accepts batch position) :
    batch.transaction.run code (upto position s.log) = batch.events := by
  have inv' := inv.processes id process held
  have all : Page.Shows ⟨position, upto position process.log, true⟩ process.log :=
    (Process.shows.1 ⟨Nat.le_trans durable (follows_bounds inv'.pending).1, rfl, fun _ => between⟩).2.2
  have shows := (inv'.durable_shows inv.chain durable).1 all
  obtain ⟨before, after, equal, events⟩ := split_entries inv.valid (shows.2 rfl)
  rw [run_congr (b := before) (by rw [events_upto, events])]
  have shorter : ∀ page : Page, page.position ≤ batch.last → page.Shows s.log → page.Shows before := by
    rintro page less ⟨same, between⟩
    refine ⟨?_, fun current entry member => between current entry (by rw [equal]; exact List.mem_append_left _ member)⟩
    rw [same, events, List.filter_filter]
    refine List.filter_congr fun event _ => ?_
    simp; omega
  have quiet : ∀ event ∈ before.events, batch.after < event.2 → ¬ batch.Conflicts event.1.key := by
    intro event member less
    rw [events, ← shows.1, all.1, List.mem_filter] at member
    exact accepts event member.1 less (by simpa using member.2)
  have valid := valid_prefix (equal ▸ inv.valid)
  rcases known with sent | ⟨page, value, computed⟩
  · obtain ⟨page, value, computed⟩ := inv.batches batch sent
    exact computed_run valid computed (fun page received less => shorter page less (inv.pages page received).2) quiet
  · refine computed_run valid computed (fun page known less => shorter page less ?_) quiet
    exact (inv'.durable_shows inv.chain (by omega)).1 (Process.shows.1 known).2.2

theorem Batch.Computed.mono {pages pages' : Page → Prop} {batch : Batch} {page : Page} {value : Key → Option Value}
    (computed : batch.Computed code pages page value) (more : ∀ page, pages page → pages' page) :
    batch.Computed code pages' page value :=
  { computed with
    fromPage := ⟨more _ computed.fromPage.1, computed.fromPage.2⟩
    fromPages := fun key read => have ⟨other, known, rest⟩ := computed.fromPages key read; ⟨other, more _ known, rest⟩ }

theorem Invariant.step {s' : State} (inv : Invariant code s) (step : Step code s s') : Invariant code s' := by
  cases step with
  | opening id file free equal =>
    subst equal
    refine inv.send rfl rfl (by simp [free]) ?_ (.inr ⟨⟨rfl, .inl ⟨rfl, rfl⟩⟩, by simpa using inv.valid⟩)
    refine ⟨List.prefix_refl _, trivial, fun file write => ?_, fun opened => ?_, by simp, fun _ => ?_⟩
    · cases write; exact ⟨by simp, rfl, ⟨rfl, .inl ⟨rfl, rfl⟩⟩, fun _ => rfl, List.prefix_refl _⟩
    · exact absurd ⟨rfl, rfl⟩ (opened _ rfl)
    · simpa [Process.log, Process.batches, State.log] using inv.valid
  | store file sent free => exact inv.store sent free
  | created id process file held write stored =>
    refine inv.set ((inv.processes id process held).created inv.chain inv.valid write stored) fun old file' held' write' => .inr ?_
    rw [held] at held'; cases held'; rw [write] at write'; cases write'
    exact ⟨file, stored, rfl⟩
  | «exists» id process file other held isOpen write stored name opening =>
    have inv' := inv.processes id process held
    cases inv'.own inv.chain write (isOpen.2 file write) stored name opening
    refine inv.set (inv'.created inv.chain inv.valid write stored) fun old file' held' write' => .inr ?_
    rw [held] at held'; cases held'; rw [write] at write'; cases write'
    exact ⟨_, stored, rfl⟩
  | replaced id process other held stored name _ =>
    have inv' := inv.processes id process held
    refine inv.set ⟨inv'.files, inv'.pending, inv'.write, inv'.last, inv'.unknown, inv'.valid⟩ fun old file held' write => .inl ?_
    rw [held] at held'; cases held'; exact write
  | write id process count held isOpen idle positive nonempty =>
    have inv' := inv.processes id process held
    have some_ : process.pending.take count ≠ [] := by simp [nonempty]; omega
    have start : process.pending.take count <+: process.pending := List.take_prefix ..
    have follows : Follows process.durable (process.pending.take count) := by
      have := inv'.pending
      rw [← List.take_append_drop count process.pending, follows_append] at this
      exact this.1
    have continues : (process.file id count).Continues process.durable := ⟨rfl, .inr ⟨some_, follows, rfl⟩⟩
    refine inv.send rfl rfl (fun old held' => by rw [held] at held'; cases held'; exact idle) ?_ ?_
    · refine ⟨inv'.files, inv'.pending, fun file write => ?_, fun _ => inv'.last (by simp [idle]), fun file member same opening => ?_,
        fun current => ?_⟩
      · cases write; exact ⟨by simp, rfl, continues, fun opening => absurd opening.2 some_, start⟩
      · have := inv'.unknown file member same opening; simp [idle] at this
      · rcases current with files | ⟨file, write, opening, files⟩
        · exact inv'.valid (.inl files)
        · cases write
          have := (inv.chain _ _ [] files).2 opening
          obtain ⟨last, member, sender⟩ := this
          have := inv'.unknown (process.file id count) (by simp only at files; rw [files]; simp) rfl opening
          simp [idle] at this
    · refine (inv'.free inv.chain).imp_right fun files => ?_
      have valid := inv'.valid (.inl files)
      refine ⟨by rw [files]; exact continues, ?_⟩
      have : process.log = (s.log ++ (process.file id count).batches.map (·.entry)) ++ (process.pending.drop count).map (·.entry) := by
        simp only [Process.log, Process.batches, State.log, files, Process.file, List.append_assoc, ← List.map_append,
          List.take_append_drop]
      exact valid_prefix (this ▸ valid)
  | read id process page held isOpen known durable =>
    have inv' := inv.processes id process held
    refine ⟨inv.chain, inv.valid, inv.requests, inv.senders, fun id p held => (inv.processes id p held).mono rfl fun _ h => h, ?_, ?_,
      inv.replies⟩
    · intro other member
      rcases List.mem_cons.1 member with rfl | member
      · refine ⟨?_, (inv'.durable_shows inv.chain durable).1 (Process.shows.1 known).2.2⟩
        obtain ⟨rest, files⟩ := inv'.files
        have := (chain_after (files ▸ inv.chain)).2.2
        rw [files] at this
        exact Nat.le_trans durable this
      · exact inv.pages other member
    · intro batch member
      obtain ⟨page, value, computed⟩ := inv.batches batch member
      exact ⟨page, value, computed.mono fun _ h => List.mem_cons_of_mem _ h⟩
  | compute batch page value computed =>
    refine ⟨inv.chain, inv.valid, inv.requests, inv.senders, fun id p held => (inv.processes id p held).mono rfl fun _ h => h, inv.pages, ?_,
      inv.replies⟩
    intro other member
    rcases List.mem_cons.1 member with rfl | member
    · exact ⟨page, value, computed⟩
    · exact inv.batches other member
  | append id process batch held isOpen known nonempty accepts =>
    refine inv.set (inv.append held isOpen known nonempty accepts) fun old file held' write => .inl ?_
    rw [held] at held'; cases held'; exact write
  | reply id process batch position held isOpen h =>
    refine ⟨inv.chain, inv.valid, inv.requests, inv.senders, fun id p held => (inv.processes id p held).mono rfl fun _ h => h, inv.pages,
      inv.batches, ?_⟩
    intro other member
    rcases List.mem_cons.1 member with rfl | member
    · obtain ⟨rest, files⟩ := (inv.processes id process held).files
      rcases h with stored | ⟨known, empty, last, durable, between, accepts⟩
      · exact .inl (by rw [← files, batchesOf_append]; exact List.mem_append_left _ stored)
      · have := (chain_after (files ▸ inv.chain)).2.2
        rw [files] at this
        exact .inr ⟨Nat.le_trans durable this, empty, (inv.reply held known last durable between accepts).trans empty⟩
    · exact inv.replies other member

theorem invariant (reachable : Reachable code s) : Invariant code s := by
  induction reachable with
  | start => exact ⟨by simp [Chain], by simp [Valid, State.log, batchesOf], by simp, by simp, by simp, by simp, by simp, by simp⟩
  | step _ _ _ step ih => exact ih.step step

/-! ## The main theorems -/

theorem refines : Refines code := by
  intro s s' reachable step
  refine ⟨(invariant reachable).valid, ?_, (invariant (.step _ _ reachable step)).valid⟩
  cases step
  case store => simp [State.log, batchesOf]
  all_goals exact List.prefix_refl _

theorem durable : Durable code := by
  intro s reachable
  have inv := invariant reachable
  exact ⟨fun page member => (inv.pages page member).2.1, fun reply member => (inv.replies reply member).imp_right (·.2)⟩

end Locket.Protocol
