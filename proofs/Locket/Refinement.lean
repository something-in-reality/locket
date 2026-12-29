import Locket.Stable

/-!
# The protocol refines the specification

The files of writes and openings that were created with the next name form a chain: each begins after the last position of the
one before it. Only a process that knows the whole chain can continue it, and its history is valid. Every other process requests
a name that exists. What a file of a compaction contains is a statement about the chain, whichever process has written it.
-/

namespace Locket.Protocol

variable {code : String → Component} {s : State} {id : Nat} {process : Process}

/-! ## Invariants -/

/-- The batches have events, and their positions follow `last` and one another. -/
def Follows : Nat → List Ordered → Prop
  | _, [] => True
  | last, ordered :: rest => last < ordered.position ∧ ordered.batch.events ≠ [] ∧ Follows ordered.last rest

def endOf (last : Nat) (batches : List Ordered) : Nat := (batches.getLast?.map (·.last)).getD last

/-- The file begins after `last`. -/
def File.Continues (file : File) (last : Nat) : Prop :=
  file.first = last + 1 ∧ file.first ≤ file.last ∧ Follows last file.batches ∧ endOf last file.batches ≤ file.last

/-- A write follows a file of the same process. -/
def Chain (files : List File) : Prop := ∀ before file after, files = before ++ file :: after →
  file.Continues (lastOf before) ∧ (¬ file.isOpening → ∃ last ∈ before.getLast?, last.process = file.process)

/-- Whether a process that knows the files `known` has read or written every file. It may not know that its last write is stored. -/
def Process.IsCurrent (process : Process) (known chain : List File) : Prop :=
  chain = known ∨ ∃ file, process.write = some file ∧ chain = known ++ [file]

/-- The history of a process: the files that it knows, and the batches that are not durable. -/
def Process.history (process : Process) (known : List File) : History := historyOf (batchesOf known ++ process.pending)

/-- Whether a name can be deleted: it is taken, and not by an opening. -/
def Deletable (chain : List File) (name : Nat) : Prop :=
  name ≤ lastOf chain ∧ ∀ file ∈ chain, file.isOpening → file.first ≠ name

/-- A compaction has names that a write in the chain has reserved, and keeps enough up to the last one. -/
structure Compaction.Invariant (c : Compaction) (chain : List File) : Prop where
  count : 0 < c.count ∧ c.start + c.count ≤ c.last + 1
  reserved : ∃ file ∈ chain, file.first < c.start ∧ file.last = c.last
  keeps : Keeps (upto c.last (historyOf (batchesOf chain)).log) c.log

/-- A batch that a process has ordered, or one without events that does not conflict with what is before it. -/
def Ordered.Invariant (ordered : Ordered) (code : String → Component) (s : State) (process : Process) (known : List File) : Prop :=
  if ordered.batch.events = [] then s.has code process ordered.batch ∧ ordered.last ≤ process.position ∧
    Between ordered.last (process.history known) ∧ ∀ event ∈ (process.history known).log,
      ordered.batch.after < event.2 → event.2 ≤ ordered.last → ¬ ordered.batch.Conflicts event.1.key
  else ordered ∈ batchesOf known ++ process.pending

/-- `known` are the files that the process has read or written. -/
structure Process.Invariant (code : String → Component) (s : State) (id : Nat) (process : Process) (known : List File) : Prop where
  isPrefix : known <+: s.chain
  durable : process.durable = lastOf known
  log : ∃ kept, process.log = kept ++ (historyOf (batchesOf known)).log.filter (process.compacted < ·.2) ∧
    Keeps (upto process.compacted (historyOf (batchesOf known)).log) kept
  compacted : process.compacted ≤ process.durable
  pending : Follows process.durable process.pending
  position : endOf process.durable process.pending ≤ process.position
  write : ∀ file, process.write = some file → file ∈ s.requests.writes ∧ file.process = id ∧ file.Continues process.durable ∧
    ¬ file.isOpening ∧ file.last ≤ process.position ∧ ∃ rest, process.pending = file.batches ++ rest ∧ Follows file.last rest
  last : ∃ last ∈ known.getLast?, last.process = id
  /-- Of its writes, a process does not know that the last one is stored. -/
  unknown : ∀ file ∈ s.chain.drop known.length, file.process = id → ¬ file.isOpening → process.write = some file
  valid : process.IsCurrent known s.chain → Valid code (process.history known)
  names : ∀ name ∈ process.names, Deletable s.chain name
  reserved : ∀ start last, process.reserved = some (start, last) → process.compacted ≤ last ∧ last ≤ process.position ∧
    ∃ file, (file ∈ known ∨ process.write = some file) ∧ file.first ≤ start ∧ file.last = last
  running : ∀ c, process.running = some c → c.Invariant s.chain
  pages : ∀ page ∈ process.pages, page.position ≤ process.position ∧
    page.Shows (process.history known) (historyOf (batchesOf known))
  replies : ∀ ordered ∈ process.replies, ordered.Invariant code s process known

structure Invariant (code : String → Component) (s : State) : Prop where
  chain : Chain s.chain
  valid : Valid code s.history
  requests : ∀ file ∈ s.requests.writes, (∃ other ∈ s.chain, other.first = file.first) ∨
    file.Continues (lastOf s.chain) ∧ Valid code (s.history ++ historyOf file.batches) ∧
      (¬ file.isOpening → ∃ process, s.processes file.process = some process ∧ process.write = some file)
  /-- A name has the write of one process. -/
  same : ∀ file ∈ s.requests.writes, ∀ other ∈ s.chain, other.first = file.first → ¬ file.isOpening → ¬ other.isOpening → other = file
  parts : ∀ part ∈ s.requests.parts, part.1.Invariant s.chain ∧ part.2 < part.1.count
  /-- An opening can arrive after the file with its name was deleted. It is not a part of the chain. -/
  stored : ∀ file ∈ s.stored.writes, file ∈ s.chain ∨ file.isOpening ∧ file.first < lastOf s.chain ∧ ∃ other ∈ s.chain, other.first = file.first
  storedParts : ∀ part ∈ s.stored.parts, part ∈ s.requests.parts ∧
    (part ∈ s.files.parts ∨ ∃ c, s.files.Complete c ∧ part.1.start + part.2 < c.start)
  files : (∀ file ∈ s.files.writes, file ∈ s.stored.writes) ∧ ∀ part ∈ s.files.parts, part ∈ s.stored.parts
  names : ∀ file ∈ s.files.writes, ∀ other ∈ s.files.writes, file.first = other.first → file = other
  /-- A file of the chain is there, or a complete compaction has replaced it. -/
  present : ∀ file ∈ s.chain, file ∈ s.files.writes ∨ ¬ file.isOpening ∧ ∃ c, s.files.Complete c ∧ file.first < c.start
  deletions : ∀ name ∈ s.deletions, Deletable s.chain name ∧ ∃ c, s.files.Complete c ∧ name < c.start
  processes : ∀ id process, s.processes id = some process → ∃ known, process.Invariant code s id known
  pages : ∀ page ∈ s.pages, page.position ≤ lastOf s.chain ∧ page.Shows s.history s.history
  batches : ∀ batch ∈ s.batches, ∃ page next value, batch.Computed code (· ∈ s.pages) page next value
  replies : ∀ ordered ∈ s.replies, ordered ∈ batchesOf s.chain ∨
    ordered.batch.events = [] ∧ ordered.last ≤ lastOf s.chain ∧
      ordered.batch.transaction.run code (upto ordered.last s.history.log) = []

/-! ## Histories and positions -/

theorem historyOf_append (a b : List Ordered) : historyOf (a ++ b) = historyOf a ++ historyOf b := by simp [historyOf]
theorem log_append (a b : History) : History.log (a ++ b) = a.log ++ b.log := by simp [History.log]
theorem batchesOf_append (a b : List File) : batchesOf (a ++ b) = batchesOf a ++ batchesOf b := by simp [batchesOf]
theorem lastOf_append (files : List File) (file : File) : lastOf (files ++ [file]) = file.last := by simp [lastOf]
theorem historyOf_single (ordered : Ordered) : historyOf [ordered] = [ordered.entry] := rfl

theorem mem_log {batches : List Ordered} {event : Event × Nat} (member : event ∈ (historyOf batches).log) :
    ∃ o ∈ batches, event ∈ (historyOf [o]).log := by
  simp only [History.log, historyOf, List.mem_flatMap, List.mem_map] at member ⊢
  obtain ⟨_, ⟨o, held, rfl⟩, member⟩ := member
  exact ⟨o, held, o.entry, ⟨o, by simp, rfl⟩, member⟩

theorem mem_ordered {o : Ordered} {event : Event × Nat} (member : event ∈ (historyOf [o]).log) :
    o.position ≤ event.2 ∧ event.2 ≤ o.last := by
  simp only [historyOf_single, History.log, List.flatMap_cons, List.flatMap_nil, List.append_nil] at member
  have := List.mem_zipIdx (x := event.1) (i := event.2) member
  have := this.2.1
  simp only [Ordered.entry] at *
  unfold Ordered.last; omega

theorem mem_events {batches : List Ordered} {event : Event × Nat} (member : event ∈ (historyOf batches).log) :
    ∃ o ∈ batches, o.position ≤ event.2 ∧ event.2 ≤ o.last := by
  obtain ⟨o, held, member⟩ := mem_log member
  exact ⟨o, held, mem_ordered member⟩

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

theorem follows_nonempty {last : Nat} {batches : List Ordered} (follows : Follows last batches) : ∀ o ∈ batches, o.batch.events ≠ [] := by
  induction batches generalizing last with
  | nil => simp
  | cons o batches ih =>
    intro other member
    rcases List.mem_cons.1 member with rfl | member
    · exact follows.2.1
    · exact ih follows.2.2 other member

/-- Batches can begin later. -/
theorem follows_later {last next : Nat} {batches : List Ordered} (follows : Follows last batches) (later : ∀ o ∈ batches, next < o.position) :
    Follows next batches := by
  cases batches with
  | nil => trivial
  | cons o batches => exact ⟨later o (by simp), follows.2⟩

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
  obtain ⟨start, less, follows, last⟩ := continues
  refine ⟨by omega, less, fun o member => ?_⟩
  have := (follows_bounds follows).2 o member; omega

theorem chain_bounds {files : List File} (chain : Chain files) : (∀ file ∈ files, file.first ≤ file.last ∧ file.last ≤ lastOf files) ∧
    ∀ o ∈ batchesOf files, o.position ≤ o.last ∧ o.last ≤ lastOf files ∧ o.batch.events ≠ [] := by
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
      · have := this.2 o member; exact ⟨this.1, by omega, this.2.2⟩
      · have member : o ∈ file.batches := by simpa [batchesOf] using member
        have := bounds.2.2 o member
        exact ⟨this.2.1, this.2.2, follows_nonempty continues.2.2.1 o member⟩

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

theorem chain_split {files : List File} {file : File} (chain : Chain files) (member : file ∈ files) :
    ∃ before after, files = before ++ file :: after ∧ (∀ other ∈ before, other.last < file.first) ∧
      ∀ other ∈ after, file.last < other.first := by
  obtain ⟨before, after, rfl⟩ := List.append_of_mem member
  refine ⟨before, after, rfl, fun other held => ?_, fun other held => ?_⟩
  · have := (chain_bounds (chain_prefix chain)).1 other held
    have := (chain_after chain).1 file (by simp); omega
  · have equal : before ++ file :: after = (before ++ [file]) ++ after := by simp
    rw [equal] at chain
    have := (chain_after chain).1 other held
    rwa [lastOf_append] at this

/-- Two files that have a position are the same. -/
theorem chain_unique {files : List File} (chain : Chain files) {a b : File} (ha : a ∈ files) (hb : b ∈ files)
    (left : a.first ≤ b.last) (right : b.first ≤ a.last) : a = b := by
  obtain ⟨before, after, rfl, earlier, later⟩ := chain_split chain ha
  rcases List.mem_append.1 hb with hb | hb
  · have := earlier b hb; omega
  · rcases List.mem_cons.1 hb with rfl | hb
    · rfl
    · have := later b hb; omega

/-! ## What is kept -/

theorem keeps_refl (log : Log) : Keeps log log := ⟨List.Sublist.refl _, fun _ => .inl rfl⟩

theorem findRev_append (a b : Log) (key : Key) : (a ++ b).findRev? (·.1.key = key) =
    (b.findRev? (·.1.key = key)).or (a.findRev? (·.1.key = key)) := by
  simp [List.findRev?_eq_find?_reverse, List.reverse_append, List.find?_append]

theorem keeps_append {log kept : Log} (keeps : Keeps log kept) (rest : Log) : Keeps (log ++ rest) (kept ++ rest) := by
  refine ⟨keeps.1.append_right rest, fun key => ?_⟩
  unfold Log.current
  rw [findRev_append, findRev_append]
  cases found : rest.findRev? (·.1.key = key) with
  | some => exact .inl rfl
  | none =>
    simp only [Option.none_or]
    exact keeps.2 key

theorem keeps_trans {a b c : Log} (first : Keeps a b) (second : Keeps b c) : Keeps a c := by
  refine ⟨second.1.trans first.1, fun key => ?_⟩
  rcases second.2 key with same | ⟨current, none⟩
  · rcases first.2 key with same' | ⟨current, none⟩
    · exact .inl (same.trans same')
    · exact .inr ⟨current, same.trans none⟩
  · exact .inr ⟨by rw [← keeps_current first, current], none⟩

theorem upto_append (position : Nat) (a b : Log) : upto position (a ++ b) = upto position a ++ upto position b := by simp [upto]

theorem upto_all {position : Nat} {log : Log} (less : ∀ event ∈ log, event.2 ≤ position) : upto position log = log := by
  simpa [upto, List.filter_eq_self] using fun event place member => less (event, place) member

theorem upto_none {position : Nat} {log : Log} (later : ∀ event ∈ log, position < event.2) : upto position log = [] := by
  rw [upto, List.filter_eq_nil_iff]; intro event member; have := later event member; simp; omega

theorem upto_later {position : Nat} {a b : Log} (later : ∀ event ∈ b, position < event.2) :
    upto position (a ++ b) = upto position a := by rw [upto_append, upto_none later, List.append_nil]

theorem sorted_append {a b : Log} : Log.Sorted (a ++ b) ↔ a.Sorted ∧ b.Sorted ∧ ∀ x ∈ a, ∀ y ∈ b, x.2 < y.2 := by
  simp [Log.Sorted, List.pairwise_append]

theorem sorted_sublist {a b : Log} (sub : a.Sublist b) (sorted : b.Sorted) : a.Sorted := List.Pairwise.sublist sub sorted

/-- An event that is not current does not become current again. -/
theorem isCurrent_append {a b : Log} (sorted : Log.Sorted (a ++ b)) {event : Event × Nat} (member : event ∈ a)
    (current : (a ++ b).isCurrent event.1 event.2) : a.isCurrent event.1 event.2 := by
  have ⟨value, found⟩ := (isCurrent_iff sorted (List.mem_append_left _ member)).1 current
  refine (isCurrent_iff (sorted_append.1 sorted).1 member).2 ⟨value, ?_⟩
  rw [findRev_append] at found
  cases later : b.findRev? (·.1.key = event.1.key) with
  | none => rwa [later, Option.none_or] at found
  | some last =>
    simp only [later, Option.some_or, Option.some.injEq] at found
    rw [List.findRev?_eq_find?_reverse] at later
    have := (sorted_append.1 sorted).2.2 event member last (List.mem_reverse.1 (List.mem_of_find?_eq_some later))
    rw [found] at this; exact absurd this (Nat.lt_irrefl _)

/-- What is kept, described by the positions that are missing. -/
theorem sublist_filter {log kept : Log} (sub : kept.Sublist log) (sorted : log.Sorted) :
    kept = log.filter (·.2 ∈ kept.map (·.2)) := by
  have := filter_sublist sub (nodup sorted) (p := (·.2 ∈ kept.map (·.2))) fun event member h => by
    simp only [decide_eq_true_eq, List.mem_map] at h
    obtain ⟨other, held, same⟩ := h
    exact unique sorted (sub.subset held) member same ▸ held
  rw [← this, eq_comm, List.filter_eq_self]
  intro event member
  simpa using ⟨event.1, member⟩

/-- A position that is not within an entry divides the entries. -/
theorem split_entries {history : History} (valid : Valid code history) {position : Nat} (between : Between position history) :
    ∃ before after, history = before ++ after ∧ before.log = upto position history.log ∧ ∀ event ∈ after.log, position < event.2 := by
  induction history using append_induction with
  | nil => exact ⟨[], [], rfl, rfl, by simp [History.log]⟩
  | append history entry ih =>
    obtain ⟨valid, _, last⟩ := valid_append.1 valid
    by_cases less : entry.position ≤ position
    · refine ⟨history ++ [entry], [], by simp, ?_, by simp [History.log]⟩
      rw [upto_all]
      intro event member
      rw [events_append, List.mem_append] at member
      have := between entry (by simp) less
      rcases member with member | member
      · have := last event member; omega
      · have := List.mem_zipIdx (x := event.1) (i := event.2) member; omega
    · obtain ⟨before, after, equal, same, later⟩ := ih valid fun entry member => between entry (by simp [member])
      have entries : ∀ event ∈ entry.events.zipIdx entry.position, position < event.2 := by
        intro event member; have := (List.mem_zipIdx (x := event.1) (i := event.2) member).1; omega
      refine ⟨before, after ++ [entry], by simp [equal], ?_, ?_⟩
      · rw [events_append, upto_later entries, same]
      · intro event member
        rw [events_append, List.mem_append] at member
        exact member.elim (later event) (entries event)

/-! ## Pages -/

theorem Page.mem_expired {page : Page} {position : Nat} :
    position ∈ page.expired ↔ position ≤ page.position ∧ position ∉ page.log.map (·.2) := by
  simp [Page.expired, Nat.lt_succ_iff]

/-- Later batches do not change what a page has. -/
theorem Page.Shows.later {page : Page} {history rest durable more : History} (shows : page.Shows history durable)
    (later : ∀ entry ∈ rest, page.position < entry.position) (sorted : Log.Sorted (durable ++ more).log) :
    page.Shows (history ++ rest) (durable ++ more) := by
  have later' : ∀ event ∈ rest.log, page.position < event.2 := by
    intro event member
    simp only [History.log, List.mem_flatMap] at member
    obtain ⟨entry, held, member⟩ := member
    have := (List.mem_zipIdx (x := event.1) (i := event.2) member).1; have := later entry held; omega
  obtain ⟨same, old, current⟩ := shows
  unfold Page.Shows
  rw [log_append, upto_later later', log_append]
  refine ⟨same, fun event member expired => ?_, fun h => ⟨(current h).1, fun entry member => ?_⟩⟩
  · rcases List.mem_append.1 member with member | member
    · have ⟨held, ended⟩ := old event member expired
      exact ⟨List.mem_append_left _ held, fun h => ended (isCurrent_append (log_append .. ▸ sorted) held h)⟩
    · have := (Page.mem_expired.1 expired).1; have := later' event member; omega
  · rcases List.mem_append.1 member with member | member
    · exact (current h).2 entry member
    · intro less; have := later entry member; omega

/-- A page has nothing of the later batches. -/
theorem Page.Shows.earlier {page : Page} {history rest durable : History} (shows : page.Shows (history ++ rest) durable)
    (later : ∀ entry ∈ rest, page.position < entry.position) : page.Shows history durable := by
  have later' : ∀ event ∈ rest.log, page.position < event.2 := by
    intro event member
    simp only [History.log, List.mem_flatMap] at member
    obtain ⟨entry, held, member⟩ := member
    have := (List.mem_zipIdx (x := event.1) (i := event.2) member).1; have := later entry held; omega
  obtain ⟨same, old, current⟩ := shows
  rw [log_append, upto_later later'] at same current
  exact ⟨same, fun event member => old event (by rw [log_append]; exact List.mem_append_left _ member), fun h =>
    ⟨(current h).1, fun entry member => (current h).2 entry (List.mem_append_left _ member)⟩⟩

/-- A batch publishes what its transaction publishes after `history`, if its pages show it and nothing conflicts. -/
theorem computed_run {history durable : History} {pages : Page → Prop} {batch : Batch} {page next : Page}
    {value : Key → Option Value} (valid : Valid code history) (computed : batch.Computed code pages page next value)
    (shows : ∀ page, pages page → batch.Uses page → page.Shows history durable)
    (following : ∀ name expired, batch.transaction = .call name none expired → next.Shows history durable)
    (isPrefix : durable <+: history)
    (quiet : ∀ event ∈ history.log, batch.after < event.2 → ¬ batch.Conflicts event.1.key) :
    batch.transaction.run code history.log = batch.events := by
  obtain ⟨known, uses⟩ := computed.fromPage
  have ⟨_, _, current⟩ := shows page known uses
  obtain ⟨before, after, rfl, same, later⟩ := split_entries valid (current uses.1).2
  refine stable before after computed valid (same ▸ (current uses.1).1) (fun event member => ?_) (fun key read => ?_) ?_
  · exact quiet event (by rw [log_append]; exact List.mem_append_right _ member) (Nat.lt_of_le_of_lt uses.2.1 (later event member))
  · obtain ⟨other, known, uses, value⟩ := computed.fromPages key read
    have ⟨_, _, current⟩ := shows other known uses
    rw [value, keeps_value (current uses.1).1]
    refine value_split (split_at (sorted valid) other.position) fun event member same => ?_
    simp only [List.mem_filter, decide_eq_true_eq] at member
    exact quiet event member.1 (Nat.lt_of_le_of_lt uses.2.1 member.2) (.inl (same ▸ read))
  · intro name expired transaction
    have ⟨same, old, _⟩ := following name expired transaction
    rw [computed.fromNext.2 name expired transaction]
    refine ⟨same, fun event member h current => ?_⟩
    have ⟨held, ended⟩ := old event member h
    obtain ⟨rest, equal⟩ := isPrefix
    rw [← equal, log_append] at current
    exact ended (isCurrent_append (by rw [← log_append, equal]; exact sorted valid) held current)

theorem Received.mono {pages pages' : Page → Prop} (more : ∀ page, pages page → pages' page) {page : Page} (read : Received pages page) :
    Received pages' page := by
  induction read with
  | page page known => exact .page page (more _ known)
  | «then» page next _ known less ih => exact .then page next ih (more _ known) less

/-- Pages that a host has read one after another show the same history as each of them. -/
theorem Received.shows {pages : Page → Prop} {history durable : History} (valid : Valid code history)
    (shows : ∀ page, pages page → page.Shows history durable) {page : Page} (read : Received pages page) : page.Shows history durable := by
  induction read with
  | page page known => exact shows page known
  | «then» page next _ known less ih =>
    have ⟨same, old, _⟩ := ih
    have ⟨same', old', _⟩ := shows next known
    have early : ∀ event ∈ page.log, event.2 ≤ page.position := fun event member => by
      rw [same] at member; exact (mem_upto.1 (List.mem_filter.1 member).1).2
    have expired : ∀ position, position ∈ (⟨next.position, page.log ++ next.log.filter (page.position < ·.2), false⟩ : Page).expired ↔
        if position ≤ page.position then position ∈ page.expired else position ∈ next.expired := by
      intro position
      simp only [Page.mem_expired, List.map_append, List.mem_append, List.mem_map, List.mem_filter, decide_eq_true_eq]
      split
      · rename_i before
        constructor
        · rintro ⟨_, none⟩; exact ⟨before, fun there => none (.inl there)⟩
        · rintro ⟨_, none⟩; exact ⟨by omega, fun there => there.elim none fun ⟨_, ⟨_, less⟩, same⟩ => by omega⟩
      · rename_i after
        constructor
        · rintro ⟨inside, none⟩; exact ⟨inside, fun ⟨event, member, same⟩ => none (.inr ⟨event, ⟨member, by omega⟩, same⟩)⟩
        · rintro ⟨inside, none⟩
          exact ⟨inside, fun there => there.elim (fun ⟨event, member, same⟩ => by have := early event member; omega) fun ⟨event, member, same⟩ => none ⟨event, member.1, same⟩⟩
    refine ⟨?_, fun event member h => ?_, nofun⟩
    · dsimp only
      have split := split_at (sorted_sublist List.filter_sublist (sorted valid) : (upto next.position history.log).Sorted) page.position
      generalize (⟨next.position, page.log ++ next.log.filter (page.position < ·.2), false⟩ : Page).expired = lacking at expired
      rw [split, List.filter_append]
      congr 1
      · rw [same, show upto page.position (upto next.position history.log) = upto page.position history.log by
          simp only [upto, List.filter_filter]; exact List.filter_congr fun event _ => by simp; omega]
        refine List.filter_congr fun event member => ?_
        exact decide_eq_decide.2 (not_congr ((expired event.2).trans (by rw [ite_eq_left (mem_upto.1 member).2])).symm)
      · rw [same', List.filter_filter, List.filter_filter]
        refine List.filter_congr fun event _ => ?_
        by_cases after : page.position < event.2
        · simp only [after, decide_true, Bool.true_and, Bool.and_true]
          exact decide_eq_decide.2 (not_congr ((expired event.2).trans (by rw [ite_eq_right (by omega)])).symm)
        · simp [after]
    · rw [expired] at h
      split at h
      · exact old event member h
      · exact old' event member h

theorem Batch.Computed.mono {pages pages' : Page → Prop} {batch : Batch} {page next : Page} {value : Key → Option Value}
    (computed : batch.Computed code pages page next value) (more : ∀ page, pages page → pages' page) :
    batch.Computed code pages' page next value :=
  { computed with
    fromPage := ⟨more _ computed.fromPage.1, computed.fromPage.2⟩
    fromNext := ⟨computed.fromNext.1.mono more, computed.fromNext.2⟩
    fromPages := fun key read => have ⟨other, known, rest⟩ := computed.fromPages key read; ⟨other, more _ known, rest⟩ }

theorem Batch.FromApp.mono {pages pages' : Page → Prop} {batch : Batch} (sent : batch.FromApp code pages) (more : ∀ page, pages page → pages' page) :
    batch.FromApp code pages' := fun h =>
  have ⟨page, next, value, computed⟩ := sent (h.imp_right fun ⟨history, durable, valid, isPrefix, shows⟩ =>
    ⟨history, durable, valid, isPrefix, fun page known => shows page (more page known)⟩)
  ⟨page, next, value, computed.mono more⟩

/-! ## The files of the storage -/

theorem deletable_append {chain : List File} {file : File} (valid : Chain (chain ++ [file])) {name : Nat}
    (deletable : Deletable chain name) : Deletable (chain ++ [file]) name := by
  have := chain_after valid
  refine ⟨Nat.le_trans deletable.1 this.2.2, fun other member opening => ?_⟩
  rcases List.mem_append.1 member with member | member
  · exact deletable.2 other member opening
  · have := this.1 other member; have := deletable.1; omega

theorem deletable_write {chain : List File} (valid : Chain chain) {file : File} (member : file ∈ chain) (write : ¬ file.isOpening) :
    Deletable chain file.first := by
  have bounds := (chain_bounds valid).1
  refine ⟨by have := bounds file member; omega, fun other held opening same => write ?_⟩
  have := bounds file member; have := bounds other held
  exact chain_unique valid held member (by omega) (by omega) ▸ opening

theorem Compaction.Invariant.deletable {c : Compaction} {chain : List File} (inv : c.Invariant chain) (valid : Chain chain) {index : Nat}
    (less : index < c.count) : Deletable chain (c.start + index) := by
  obtain ⟨file, member, first, last⟩ := inv.reserved
  have := inv.count
  have bounds := (chain_bounds valid).1 file member
  refine ⟨by omega, fun other held opening same => ?_⟩
  have := (chain_bounds valid).1 other held
  cases chain_unique valid held member (by omega) (by omega); omega

theorem Compaction.Invariant.append {c : Compaction} {chain : List File} (inv : c.Invariant chain) {file : File}
    (valid : Chain (chain ++ [file])) : c.Invariant (chain ++ [file]) := by
  obtain ⟨other, member, first, last⟩ := inv.reserved
  refine ⟨inv.count, ⟨other, List.mem_append_left _ member, first, last⟩, ?_⟩
  rw [batchesOf_append, historyOf_append, log_append, upto_later]
  · exact inv.keeps
  · intro event member'
    obtain ⟨o, held, less⟩ := mem_events member'
    have := (chain_after valid).2.1 o held
    have := ((chain_bounds (chain_prefix valid)).1 other member).2; omega

/-- A complete compaction, unless it is the empty log, is right. -/
theorem Invariant.complete (inv : Invariant code s) {c : Compaction} (complete : s.files.Complete c) :
    c = ⟨0, 0, 0, []⟩ ∨ c.Invariant s.chain := by
  rcases complete with empty | ⟨positive, all⟩
  · exact .inl empty
  · exact .inr (inv.parts _ (inv.storedParts _ (inv.files.2 _ (all 0 positive))).1).1

theorem Invariant.complete_bounds (inv : Invariant code s) {c : Compaction} (complete : s.files.Complete c) :
    c.start ≤ c.last ∧ c.last ≤ lastOf s.chain := by
  rcases inv.complete complete with rfl | right
  · simp
  · obtain ⟨file, member, _, last⟩ := right.reserved
    have := right.count; have := (chain_bounds inv.chain).1 file member; omega

theorem exists_max {α} (list : List α) (f : α → Nat) (p : α → Prop) (some_ : ∃ x ∈ list, p x) :
    ∃ x ∈ list, p x ∧ ∀ y ∈ list, p y → f y ≤ f x := by
  induction list with
  | nil => simp at some_
  | cons a list ih =>
    by_cases rest : ∃ x ∈ list, p x
    · obtain ⟨x, member, holds, most⟩ := ih rest
      by_cases first : p a ∧ f x < f a
      · refine ⟨a, by simp, first.1, fun y member h => ?_⟩
        rcases List.mem_cons.1 member with rfl | member
        · exact Nat.le_refl _
        · have := most y member h; omega
      · refine ⟨x, by simp [member], holds, fun y member h => ?_⟩
        rcases List.mem_cons.1 member with rfl | member
        · exact Nat.le_of_not_lt fun less => first ⟨h, less⟩
        · exact most y member h
    · obtain ⟨x, member, holds⟩ := some_
      rcases List.mem_cons.1 member with rfl | member
      · refine ⟨x, by simp, holds, fun y member h => ?_⟩
        rcases List.mem_cons.1 member with rfl | member
        · exact Nat.le_refl _
        · exact absurd ⟨y, member, h⟩ rest
      · exact absurd ⟨x, member, holds⟩ rest

/-- There is a last complete compaction. -/
theorem exists_last (files : Files) : ∃ c, files.Complete c ∧ ∀ other, files.Complete other → other.start ≤ c.start := by
  obtain ⟨c, _, complete, most⟩ := exists_max (⟨0, 0, 0, []⟩ :: files.parts.map (·.1)) (·.start) files.Complete ⟨_, by simp, .inl rfl⟩
  refine ⟨c, complete, fun other h => most other ?_ h⟩
  rcases h with rfl | ⟨positive, all⟩
  · simp
  · exact List.mem_cons_of_mem _ (List.mem_map.2 ⟨_, all 0 positive, rfl⟩)

theorem le_foldl (list : List Nat) (start : Nat) : start ≤ list.foldl max start ∧ (∀ x ∈ list, x ≤ list.foldl max start) ∧
    (list.foldl max start = start ∨ list.foldl max start ∈ list) := by
  induction list generalizing start with
  | nil => simp
  | cons a list ih =>
    obtain ⟨first, all, mem⟩ := ih (max start a)
    refine ⟨by simp only [List.foldl_cons]; omega, fun x member => ?_, ?_⟩
    · rcases List.mem_cons.1 member with rfl | member
      · simp only [List.foldl_cons]; omega
      · exact all x member
    · simp only [List.foldl_cons, List.mem_cons]
      rcases mem with same | mem
      · rw [same]; omega
      · exact .inr (.inr mem)

/-- The next name follows the last position of the chain. -/
theorem Invariant.next (inv : Invariant code s) : s.files.next = lastOf s.chain + 1 := by
  unfold Files.next
  have ⟨_, all, mem⟩ := le_foldl (s.files.writes.map (·.last) ++ s.files.parts.map (·.1.last)) 0
  generalize List.foldl max 0 _ = last at all mem
  have bounds := (chain_bounds inv.chain).1
  have least : ∀ x ∈ s.files.writes.map (·.last) ++ s.files.parts.map (·.1.last), x ≤ lastOf s.chain := by
    intro x member
    rcases List.mem_append.1 member with member | member <;> obtain ⟨file, held, rfl⟩ := List.mem_map.1 member
    · rcases inv.stored file (inv.files.1 file held) with member | ⟨opening, less, _⟩
      · exact (bounds file member).2
      · rw [← opening.1]; exact Nat.le_of_lt less
    · obtain ⟨other, member, _, last⟩ := (inv.parts _ (inv.storedParts _ (inv.files.2 _ held)).1).1.reserved
      rw [← last]; exact (bounds other member).2
  have most : lastOf s.chain ≤ last := by
    cases files : s.chain using append_induction with
    | nil => simp [lastOf]
    | append files file =>
      rw [lastOf_append]
      have member : file ∈ s.chain := by simp [files]
      rcases inv.present file member with held | ⟨_, c, complete, less⟩
      · exact all _ (List.mem_append_left _ (List.mem_map.2 ⟨file, held, rfl⟩))
      · rcases complete with rfl | ⟨positive, parts⟩
        · simp at less
        · have held := parts 0 positive
          have right := (inv.parts _ (inv.storedParts _ (inv.files.2 _ held)).1).1
          obtain ⟨other, member', first, last⟩ := right.reserved
          have count : 0 < c.count ∧ c.start + c.count ≤ c.last + 1 := right.count
          have first : other.first < c.start := first
          have := (bounds other member').2; have := bounds file member
          have equal : lastOf s.chain = file.last := by rw [files, lastOf_append]
          simp only at last this less
          have same := chain_unique inv.chain member member' (by omega) (by omega)
          have most := all c.last (List.mem_append_right _ (List.mem_map.2 ⟨_, held, rfl⟩))
          subst same; omega
  have := mem.elim (fun h => h ▸ Nat.zero_le _) (least last); omega

/-- Files with increasing names are determined by which they are. -/
theorem increasing_unique : ∀ a b : List File, a.Pairwise (·.first < ·.first) → b.Pairwise (·.first < ·.first) →
    (∀ x, x ∈ a ↔ x ∈ b) → a = b := by
  intro a
  induction a with
  | nil => intro b _ _ same; cases b with
    | nil => rfl
    | cons x b => exact absurd ((same x).2 (by simp)) (by simp)
  | cons x a ih =>
    intro b ha hb same
    cases b with
    | nil => exact absurd ((same x).1 (by simp)) (by simp)
    | cons y b =>
      rw [List.pairwise_cons] at ha hb
      have equal : x = y := by
        rcases List.mem_cons.1 ((same x).1 (by simp)) with h | h
        · exact h
        · rcases List.mem_cons.1 ((same y).2 (by simp)) with h' | h'
          · exact h'.symm
          · have := hb.1 x h; have := ha.1 y h'; omega
      subst equal
      congr 1
      refine ih b ha.2 hb.2 fun z => ⟨fun h => ?_, fun h => ?_⟩
      · refine (List.mem_cons.1 ((same z).1 (by simp [h]))).resolve_left fun h' => ?_
        have := ha.1 z h; subst h'; omega
      · refine (List.mem_cons.1 ((same z).2 (by simp [h]))).resolve_left fun h' => ?_
        have := hb.1 z h; subst h'; omega

/-- The last complete compaction and the chain after it are what a process reads. -/
theorem Invariant.split (inv : Invariant code s) {c : Compaction} (complete : s.files.Complete c)
    (last : ∀ other, s.files.Complete other → other.start ≤ c.start) : ∃ before after, s.chain = before ++ after ∧
      lastOf before = c.last ∧ Keeps (historyOf (batchesOf before)).log c.log ∧ s.files.Read c after := by
  have split : ∃ before after, s.chain = before ++ after ∧ lastOf before = c.last ∧ Keeps (historyOf (batchesOf before)).log c.log := by
    rcases inv.complete complete with rfl | right
    · exact ⟨[], s.chain, rfl, rfl, keeps_refl _⟩
    · obtain ⟨file, member, _, last⟩ := right.reserved
      obtain ⟨before, after, equal⟩ := List.append_of_mem member
      have equal : s.chain = (before ++ [file]) ++ after := by simp [equal]
      refine ⟨before ++ [file], after, equal, by rw [lastOf_append, last], ?_⟩
      have chain := equal ▸ inv.chain
      have keeps := right.keeps
      rw [equal, batchesOf_append, historyOf_append, log_append, upto_later, upto_all] at keeps
      · exact keeps
      · intro event member
        obtain ⟨o, held, _, less⟩ := mem_events member
        have := (chain_bounds (chain_prefix chain)).2 o held
        rw [lastOf_append] at this; omega
      · intro event member
        obtain ⟨o, held, less, _⟩ := mem_events member
        have := (chain_after chain).2.1 o held
        rw [lastOf_append] at this; omega
  obtain ⟨before, after, equal, position, keeps⟩ := split
  refine ⟨before, after, equal, position, keeps, complete, last, fun file => ?_, ?_⟩
  · have chain := equal ▸ inv.chain
    have bounds := chain_bounds (chain_prefix chain)
    -- A name after the compaction is that of a file of the chain, and the file is there.
    have there : ∀ file ∈ s.chain, c.last < file.first → file ∈ s.files.writes := by
      intro file member less
      refine (inv.present file member).resolve_right fun ⟨_, other, complete', less'⟩ => ?_
      have := last other complete'; have := inv.complete_bounds complete; omega
    constructor
    · intro member
      have less := (chain_after chain).1 file member
      rw [position] at less
      exact ⟨there file (by rw [equal]; exact List.mem_append_right _ member) less, less⟩
    · rintro ⟨held, less⟩
      have member : file ∈ s.chain := by
        rcases inv.stored file (inv.files.1 file held) with member | ⟨_, _, other, member, same⟩
        · exact member
        · exact inv.names other (there other member (by omega)) file held same ▸ member
      rw [equal, List.mem_append] at member
      refine member.resolve_left fun member => ?_
      have := bounds.1 file member; omega
  · have order : ∀ files : List File, Chain (before ++ files) → files.Pairwise (·.first < ·.first) := by
      intro files chain
      induction files using append_induction with
      | nil => exact .nil
      | append files file ih =>
        rw [← List.append_assoc] at chain
        rw [List.pairwise_append]
        refine ⟨ih (chain_prefix chain), by simp, fun a ha b hb => ?_⟩
        cases List.mem_singleton.1 hb
        have := (chain_bounds (chain_prefix chain)).1 a (List.mem_append_right _ ha)
        have := (chain_after chain).1 file (by simp); omega
    exact order after (equal ▸ inv.chain)

theorem Invariant.read (inv : Invariant code s) {c : Compaction} {writes : List File} (read : s.files.Read c writes) :
    ∃ before, s.chain = before ++ writes ∧ lastOf before = c.last ∧ Keeps (historyOf (batchesOf before)).log c.log := by
  obtain ⟨before, after, equal, position, keeps, read'⟩ := inv.split read.isComplete read.isLast
  have := increasing_unique writes after read.inOrder read'.inOrder fun file => (read.isAfter file).trans (read'.isAfter file).symm
  exact ⟨before, this ▸ equal, position, keeps⟩

/-! ## What a process has -/

theorem Process.history_append {known : List File} :
    process.history known = historyOf (batchesOf known) ++ historyOf process.pending := historyOf_append ..

theorem Process.history_log : (process.history known).log = (historyOf (batchesOf known)).log ++ (historyOf process.pending).log := by
  rw [Process.history, historyOf_append, log_append]

theorem known_later {chain known rest : List File} (valid : Chain chain) (equal : known ++ rest = chain) :
    ∀ entry ∈ historyOf (batchesOf rest), lastOf known < entry.position := by
  intro entry member
  obtain ⟨o, held, rfl⟩ := List.mem_map.1 member
  exact (chain_after (equal ▸ valid)).2.1 o held

theorem known_bounds {chain known : List File} (valid : Chain chain) (isPrefix : known <+: chain) {event : Event × Nat}
    (member : event ∈ (historyOf (batchesOf known)).log) : event.2 ≤ lastOf known := by
  obtain ⟨rest, rfl⟩ := isPrefix
  obtain ⟨o, held, _, less⟩ := mem_events member
  have := (chain_bounds (chain_prefix valid)).2 o held; omega

theorem known_sorted {known : List File} (valid : Valid code s.history) (isPrefix : known <+: s.chain) :
    (historyOf (batchesOf known)).log.Sorted := by
  obtain ⟨rest, equal⟩ := isPrefix
  have := sorted valid
  rw [State.history, ← equal, batchesOf_append, historyOf_append, log_append] at this
  exact (sorted_append.1 this).1

namespace Process.Invariant

variable {known : List File}

theorem keeps (inv : process.Invariant code s id known) (valid : Valid code s.history) :
    Keeps (historyOf (batchesOf known)).log process.log := by
  obtain ⟨kept, equal, keeps⟩ := inv.log
  rw [equal]
  conv => arg 1; rw [split_at (known_sorted valid inv.isPrefix) process.compacted]
  exact keeps_append keeps _

theorem keeps_events (inv : process.Invariant code s id known) (valid : Valid code s.history) :
    Keeps (process.history known).log process.events := by
  rw [Process.history_log]; exact keeps_append (inv.keeps valid) _

/-- What a process does not have was superseded in the files that it knows, before its last compaction. -/
theorem missing (inv : process.Invariant code s id known) (valid : Valid code s.history) {event : Event × Nat}
    (member : event ∈ (process.history known).log) (other : event ∉ process.events) :
    event.2 ≤ process.compacted ∧ event ∈ (historyOf (batchesOf known)).log ∧
      ¬ (historyOf (batchesOf known)).log.isCurrent event.1 event.2 := by
  rw [Process.history_log, List.mem_append] at member
  rw [Process.events, List.mem_append, not_or] at other
  have member := member.resolve_right other.2
  refine ⟨?_, member, fun current => other.1 (keeps_mem (known_sorted valid inv.isPrefix) (inv.keeps valid) member current)⟩
  obtain ⟨kept, equal, _⟩ := inv.log
  rw [equal, List.mem_append, not_or] at other
  exact Nat.le_of_not_lt fun less => other.1.2 (List.mem_filter.2 ⟨member, decide_eq_true less⟩)

/-- The positions of what a process has. -/
theorem bounds (inv : process.Invariant code s id known) (chain : Chain s.chain) {o : Ordered}
    (member : o ∈ batchesOf known ++ process.pending) : o.position ≤ o.last ∧ o.last ≤ process.position ∧ o.batch.events ≠ [] ∧
      (o ∈ process.pending → process.durable < o.position) ∧ (o ∉ process.pending → o.last ≤ process.durable) := by
  have pending := follows_bounds inv.pending
  have := inv.position
  rcases List.mem_append.1 member with member | member
  · obtain ⟨rest, equal⟩ := inv.isPrefix
    have less := (chain_bounds (chain_prefix (equal ▸ chain))).2 o member
    rw [← inv.durable] at less
    refine ⟨less.1, by omega, less.2.2, fun h => ?_, fun _ => less.2.1⟩
    exact (pending.2 o h).1
  · have less := pending.2 o member
    exact ⟨less.2.1, by omega, follows_nonempty inv.pending o member, fun _ => less.1, fun h => absurd member h⟩

theorem event_bounds (inv : process.Invariant code s id known) (chain : Chain s.chain) {event : Event × Nat}
    (member : event ∈ (process.history known).log) : event.2 ≤ process.position := by
  obtain ⟨o, held, less⟩ := mem_events member
  have := (inv.bounds chain held).2.1; omega

theorem entry_bounds (inv : process.Invariant code s id known) (chain : Chain s.chain) : Between process.position (process.history known) := by
  intro entry member _
  obtain ⟨o, held, rfl⟩ := List.mem_map.1 member
  exact (inv.bounds chain held).2.1

theorem pending_later (inv : process.Invariant code s id known) : ∀ entry ∈ historyOf process.pending, process.durable < entry.position := by
  intro entry member
  obtain ⟨o, held, rfl⟩ := List.mem_map.1 member
  exact ((follows_bounds inv.pending).2 o held).1

/-- The batches of a process that knows the whole chain continue those of the storage. -/
theorem current (inv : process.Invariant code s id known) (current : process.IsCurrent known s.chain) :
    ∃ rest, batchesOf known ++ process.pending = batchesOf s.chain ++ rest ∧ ∀ o ∈ rest, lastOf s.chain < o.position := by
  rcases current with files | ⟨file, write, files⟩
  · refine ⟨process.pending, by rw [files], fun o member => ?_⟩
    rw [files, ← inv.durable]; exact ((follows_bounds inv.pending).2 o member).1
  · obtain ⟨_, _, _, _, _, rest, pending, follows⟩ := inv.write file write
    refine ⟨rest, by simp [files, pending, batchesOf], fun o member => ?_⟩
    rw [files, lastOf_append]; exact ((follows_bounds follows).2 o member).1

/-- A process can create a file with the next name only if it knows the whole chain. -/
theorem free (inv : process.Invariant code s id known) (chain : Chain s.chain) :
    (∃ file ∈ s.chain, file.first = process.durable + 1) ∨ s.chain = known := by
  by_cases taken : ∃ file ∈ s.chain, file.first = process.durable + 1
  · exact .inl taken
  · exact .inr (chain_all chain inv.isPrefix fun file member same => taken ⟨file, member, inv.durable ▸ same⟩)

/-- The file with the next name is the write of the process or an opening. -/
theorem own (inv : process.Invariant code s id known) (chain : Chain s.chain) {other : File} (stored : other ∈ s.chain)
    (name : other.first = process.durable + 1) (opening : ¬ other.isOpening) : process.write = some other := by
  obtain ⟨rest, files⟩ := chain_next chain inv.isPrefix stored (inv.durable ▸ name)
  obtain ⟨last, member, same⟩ := (chain _ _ _ files).2 opening
  obtain ⟨last', member', sender⟩ := inv.last
  cases Option.mem_unique member member'
  exact inv.unknown other (by rw [files]; simp) (same ▸ sender) opening

theorem mono {s' : State} (inv : process.Invariant code s id known) (chain : s'.chain = s.chain)
    (requests : ∀ file ∈ s.requests.writes, file ∈ s'.requests.writes) (batches : ∀ batch ∈ s.batches, batch ∈ s'.batches) :
    process.Invariant code s' id known := by
  have h := inv
  constructor <;> try (rw [chain])
  · exact h.isPrefix
  · exact h.durable
  · exact h.log
  · exact h.compacted
  · exact h.pending
  · exact h.position
  · intro file write; have ⟨sent, rest⟩ := h.write file write; exact ⟨requests file sent, rest⟩
  · exact h.last
  · exact h.unknown
  · exact h.valid
  · exact h.names
  · exact h.reserved
  · exact h.running
  · exact h.pages
  · intro ordered member
    have := h.replies ordered member
    unfold Ordered.Invariant at this ⊢
    split at this
    · rename_i empty
      rw [ite_eq_left empty]
      exact ⟨this.1.imp_left (batches _), this.2⟩
    · rename_i nonempty; rw [ite_eq_right nonempty]; exact this

end Process.Invariant

/-! ## Changes of one process -/

/-- A process changes, and does not forget a write whose name is free. -/
theorem Invariant.set (inv : Invariant code s) {known : List File} (process' : process.Invariant code s id known)
    (write : ∀ old file, s.processes id = some old → old.write = some file →
      process.write = some file ∨ ∃ other ∈ s.chain, other.first = file.first) : Invariant code (s.set id process) := by
  refine { inv with requests := fun file sent => ?_, processes := fun other p h => ?_ }
  · rcases inv.requests file sent with taken | ⟨continues, valid, sender⟩
    · exact .inl taken
    · by_cases taken : ∃ other ∈ s.chain, other.first = file.first
      · exact .inl taken
      · refine .inr ⟨continues, valid, fun opening => ?_⟩
        obtain ⟨old, held, write'⟩ := sender opening
        by_cases same : file.process = id
        · exact ⟨process, by simp [State.set, same], (write old file (same ▸ held) write').resolve_right taken⟩
        · exact ⟨old, by simp [State.set, same, held], write'⟩
  · simp only [State.set] at h
    split at h
    · cases h; subst_vars; exact ⟨known, process'.mono rfl (fun _ h => h) fun _ h => h⟩
    · have ⟨known, held⟩ := inv.processes other p h; exact ⟨known, held.mono rfl (fun _ h => h) fun _ h => h⟩

/-- A process requests to create the file of a write. -/
theorem Invariant.send (inv : Invariant code s) {file : File} {known : List File} (sender : file.process = id)
    (write : process.write = some file) (old : ∀ old, s.processes id = some old → old.write = none)
    (process' : process.Invariant code { s with requests := { s.requests with writes := file :: s.requests.writes } } id known)
    (same : ∀ other ∈ s.chain, other.first = file.first → ¬ other.isOpening → other = file)
    (request : (∃ other ∈ s.chain, other.first = file.first) ∨
      file.Continues (lastOf s.chain) ∧ Valid code (s.history ++ historyOf file.batches)) :
    Invariant code { s.set id process with requests := { s.requests with writes := file :: s.requests.writes } } := by
  have set : ∀ other p, (if other = id then some process else s.processes other) = some p →
      other = id ∧ process = p ∨ s.processes other = some p := by grind
  refine { inv with requests := fun other sent => ?_, same := fun other sent => ?_, processes := fun other p h => ?_ }
  · rcases List.mem_cons.1 sent with rfl | sent
    · exact request.imp_right fun ⟨continues, valid⟩ => ⟨continues, valid, fun _ => ⟨process, by simp [State.set, sender], write⟩⟩
    · refine (inv.requests other sent).imp_right fun ⟨continues, valid, sender'⟩ => ⟨continues, valid, fun opening => ?_⟩
      obtain ⟨p, held, write'⟩ := sender' opening
      refine ⟨p, ?_, write'⟩
      have : other.process ≠ id := fun same => by have := old p (same ▸ held); simp [write'] at this
      simp [State.set, this, held]
  · rcases List.mem_cons.1 sent with rfl | sent
    · exact fun g member name _ opening => same g member name opening
    · exact inv.same other sent
  · rcases set other p h with ⟨rfl, rfl⟩ | held
    · exact ⟨known, process'.mono rfl (fun _ h => h) fun _ h => h⟩
    · have ⟨known, held⟩ := inv.processes other p held
      exact ⟨known, held.mono rfl (fun _ h => List.mem_cons_of_mem _ h) fun _ h => h⟩

/-! ## Changes of the storage -/

/-- The chain grows by a file. -/
theorem Process.Invariant.extend {s' : State} {known : List File} (inv : process.Invariant code s id known)
    {file : File} (chain : s'.chain = s.chain ++ [file]) (chained : Chain (s.chain ++ [file]))
    (requests : s'.requests = s.requests) (batches : s'.batches = s.batches)
    (sender : file.process = id → ¬ file.isOpening → process.write = some file) : process.Invariant code s' id known := by
  have h := inv
  constructor <;> try (rw [chain])
  · exact h.isPrefix.trans (List.prefix_append ..)
  · exact h.durable
  · exact h.log
  · exact h.compacted
  · exact h.pending
  · exact h.position
  · rw [requests]; exact h.write
  · exact h.last
  · intro other member same opening
    rw [List.drop_append_of_le_length h.isPrefix.length_le, List.mem_append] at member
    rcases member with member | member
    · exact h.unknown other member same opening
    · cases List.mem_singleton.1 member; exact sender same opening
  · rintro (files | ⟨other, write, files⟩)
    · have := h.isPrefix.length_le
      have := congrArg List.length files
      simp at this; omega
    · exact h.valid (.inl (List.append_inj' files rfl).1)
  · exact fun name member => deletable_append chained (h.names name member)
  · exact h.reserved
  · exact fun c running => (h.running c running).append chained
  · exact h.pages
  · intro ordered member
    have := h.replies ordered member
    unfold Ordered.Invariant State.has at this ⊢
    rwa [batches]

/-- The processes do not notice a change of the storage that leaves the chain as it is. -/
theorem Invariant.others (inv : Invariant code s) {s' : State} (processes : s'.processes = s.processes) (chain : s'.chain = s.chain)
    (requests : ∀ file ∈ s.requests.writes, file ∈ s'.requests.writes) (batches : ∀ batch ∈ s.batches, batch ∈ s'.batches) :
    ∀ id process, s'.processes id = some process → ∃ known, process.Invariant code s' id known := by
  intro id process held
  have ⟨known, inv'⟩ := inv.processes id process (processes ▸ held)
  exact ⟨known, inv'.mono chain requests batches⟩

/-- The storage creates a file of a write or an opening. -/
theorem Invariant.create (inv : Invariant code s) {file : File} (sent : file ∈ s.requests.writes)
    (free : ∀ other ∈ s.files.writes, other.first ≠ file.first) : Invariant code { s with
      files := { s.files with writes := s.files.writes ++ [file] }
      stored := { s.stored with writes := file :: s.stored.writes }
      chain := if file.first = lastOf s.chain + 1 then s.chain ++ [file] else s.chain } := by
  have files : (∀ other ∈ s.files.writes ++ [file], other ∈ file :: s.stored.writes) ∧ ∀ part ∈ s.files.parts, part ∈ s.stored.parts := by
    refine ⟨fun other member => ?_, inv.files.2⟩
    rcases List.mem_append.1 member with member | member
    · exact List.mem_cons_of_mem _ (inv.files.1 other member)
    · cases List.mem_singleton.1 member; simp
  have names : ∀ a ∈ s.files.writes ++ [file], ∀ b ∈ s.files.writes ++ [file], a.first = b.first → a = b := by
    intro a ha b hb same
    simp only [List.mem_append, List.mem_singleton] at ha hb
    rcases ha with ha | rfl <;> rcases hb with hb | rfl
    · exact inv.names a ha b hb same
    · exact absurd same (free a ha)
    · exact absurd same.symm (free b hb)
    · rfl
  by_cases last : file.first = lastOf s.chain + 1
  · rw [ite_eq_left last]
    have untaken : ¬ ∃ other ∈ s.chain, other.first = file.first := fun ⟨other, member, same⟩ => by
      have := (chain_bounds inv.chain).1 other member; omega
    obtain ⟨continues, valid, sender⟩ := (inv.requests file sent).resolve_left untaken
    -- Only the process whose write it is can create a file with the next name.
    have owner : ∀ other ∈ s.requests.writes, other.first = file.first → ¬ other.isOpening → ∃ process known,
        process.Invariant code s other.process known ∧ process.write = some other ∧ s.processes other.process = some process ∧ s.chain = known := by
      intro other sent same opening
      obtain ⟨_, _, sender⟩ := (inv.requests other sent).resolve_left (same ▸ untaken)
      obtain ⟨process, held, write⟩ := sender opening
      obtain ⟨known, inv'⟩ := inv.processes _ process held
      refine ⟨process, known, inv', write, held, (inv'.free inv.chain).resolve_left fun ⟨g, member, name⟩ => ?_⟩
      exact untaken ⟨g, member, name.trans ((inv'.write other write).2.2.1.1.symm.trans same)⟩
    have chained : Chain (s.chain ++ [file]) := by
      refine chain_append.2 ⟨inv.chain, continues, fun opening => ?_⟩
      obtain ⟨process, known, inv', _, _, equal⟩ := owner file sent rfl opening
      rw [equal]; exact inv'.last
    have history : historyOf (batchesOf (s.chain ++ [file])) = s.history ++ historyOf file.batches := by
      rw [batchesOf_append, historyOf_append]; simp [State.history, batchesOf]
    have valid : Valid code (historyOf (batchesOf (s.chain ++ [file]))) := history ▸ valid
    have more := (chain_after chained).2.2
    have later : ∀ entry ∈ historyOf file.batches, lastOf s.chain < entry.position := by
      intro entry member
      obtain ⟨o, held, rfl⟩ := List.mem_map.1 member
      exact ((continues_bounds continues).2.2 o held).1
    constructor
    · exact chained
    · exact valid
    · intro other sent'
      by_cases same : other.first = file.first
      · exact .inl ⟨file, by simp, same.symm⟩
      · rcases inv.requests other sent' with ⟨taken, member, name⟩ | ⟨continues', _⟩
        · exact .inl ⟨taken, List.mem_append_left _ member, name⟩
        · exact absurd (continues'.1.trans continues.1.symm) same
    · intro other sent' g member name opening opening'
      rcases List.mem_append.1 member with member | member
      · exact inv.same other sent' g member name opening opening'
      · cases List.mem_singleton.1 member
        obtain ⟨p, known, inv₁, write₁, held₁, equal₁⟩ := owner other sent' name.symm opening
        obtain ⟨q, known', inv₂, write₂, held₂, equal₂⟩ := owner file sent rfl opening'
        obtain ⟨_, last₁, process₁⟩ := inv₁.last
        obtain ⟨_, last₂, process₂⟩ := inv₂.last
        rw [← equal₁] at last₁; rw [← equal₂] at last₂
        cases Option.mem_unique last₁ last₂
        rw [← process₁, process₂, held₂] at held₁
        cases held₁
        exact Option.some.inj (write₂.symm.trans write₁)
    · exact fun part sent => ⟨(inv.parts part sent).1.append chained, (inv.parts part sent).2⟩
    · intro other member
      rcases List.mem_cons.1 member with rfl | member
      · exact .inl (by simp)
      · rcases inv.stored other member with member | ⟨opening, less, g, member, same⟩
        · exact .inl (List.mem_append_left _ member)
        · exact .inr ⟨opening, Nat.lt_of_lt_of_le less more, g, List.mem_append_left _ member, same⟩
    · exact inv.storedParts
    · exact files
    · exact names
    · intro other member
      rcases List.mem_append.1 member with member | member
      · exact (inv.present other member).imp_left (List.mem_append_left _)
      · cases List.mem_singleton.1 member; exact .inl (by simp)
    · exact fun name member => ⟨deletable_append chained (inv.deletions name member).1, (inv.deletions name member).2⟩
    · intro id process held
      have ⟨known, inv'⟩ := inv.processes id process held
      refine ⟨known, inv'.extend rfl chained rfl rfl fun same opening => ?_⟩
      obtain ⟨p, _, _, write, held', _⟩ := owner file sent rfl opening
      rw [same, held] at held'
      cases held'; exact write
    · intro page member
      have ⟨less, shows⟩ := inv.pages page member
      refine ⟨Nat.le_trans less more, ?_⟩
      show page.Shows (historyOf (batchesOf (s.chain ++ [file]))) (historyOf (batchesOf (s.chain ++ [file])))
      rw [history]
      exact shows.later (fun entry member => Nat.lt_of_le_of_lt less (later entry member)) (history ▸ sorted valid)
    · exact inv.batches
    · intro ordered member
      refine (inv.replies ordered member).imp (fun h => by rw [batchesOf_append]; exact List.mem_append_left _ h) fun ⟨empty, less, run⟩ => ?_
      refine ⟨empty, Nat.le_trans less more, ?_⟩
      show Transaction.run code (upto ordered.last (historyOf (batchesOf (s.chain ++ [file]))).log) _ = []
      rw [history, log_append, upto_later]
      · exact run
      · intro event member
        obtain ⟨o, held, first, _⟩ := mem_events member
        have := ((continues_bounds continues).2.2 o held).1; omega
  · rw [ite_eq_right last]
    -- The name was taken and is free, so a compaction has replaced its file.
    obtain ⟨other, member, same⟩ := (inv.requests file sent).resolve_right fun ⟨continues, _⟩ => last continues.1
    have ⟨write, c, complete, less⟩ := (inv.present other member).resolve_left fun held => free other held same
    have bounds := inv.complete_bounds complete
    refine { inv with processes := inv.others rfl rfl (fun _ h => h) fun _ h => h, stored := fun g member' => ?_, files := files, names := names, present := fun g member => ?_ }
    · rcases List.mem_cons.1 member' with rfl | member'
      · by_cases opening : g.isOpening
        · exact .inr ⟨opening, by simp only; omega, other, member, same⟩
        · exact .inl (inv.same g sent other member same opening write ▸ member)
      · exact inv.stored g member'
    · exact (inv.present g member).imp_left (List.mem_append_left _)

/-- More files of compactions do not make one incomplete. -/
theorem Files.Complete.put {files : Files} {c : Compaction} (complete : files.Complete c) (part : Compaction × Nat) :
    Files.Complete { files with parts := part :: files.parts } c :=
  complete.imp_right fun ⟨positive, all⟩ => ⟨positive, fun index less => List.mem_cons_of_mem _ (all index less)⟩

theorem Invariant.put (inv : Invariant code s) {part : Compaction × Nat} (sent : part ∈ s.requests.parts) :
    Invariant code { s with files := { s.files with parts := part :: s.files.parts }
                            stored := { s.stored with parts := part :: s.stored.parts } } := by
  refine { inv with processes := inv.others rfl rfl (fun _ h => h) fun _ h => h
                    storedParts := fun other member => ?_, files := ⟨inv.files.1, fun other member => ?_⟩
                    present := fun file member => ?_, deletions := fun name member => ?_ }
  · rcases List.mem_cons.1 member with rfl | member
    · exact ⟨sent, .inl (by simp)⟩
    · have ⟨sent', there⟩ := inv.storedParts other member
      exact ⟨sent', there.imp (List.mem_cons_of_mem _) fun ⟨c, complete, less⟩ => ⟨c, complete.put part, less⟩⟩
  · rcases List.mem_cons.1 member with rfl | member
    · simp
    · exact List.mem_cons_of_mem _ (inv.files.2 other member)
  · exact (inv.present file member).imp_right fun ⟨write, c, complete, less⟩ => ⟨write, c, complete.put part, less⟩
  · have ⟨deletable, c, complete, less⟩ := inv.deletions name member
    exact ⟨deletable, c, complete.put part, less⟩

theorem Invariant.delete (inv : Invariant code s) {name : Nat} (sent : name ∈ s.deletions) : Invariant code { s with files := {
    writes := s.files.writes.filter (·.first ≠ name)
    parts := s.files.parts.filter fun (c, index) => c.start + index ≠ name } } := by
  obtain ⟨deletable, last, complete, less⟩ := inv.deletions name sent
  -- A compaction that is not complete anymore has a later one that is.
  have still : ∀ c, s.files.Complete c → ∃ d, Files.Complete {
      writes := s.files.writes.filter (·.first ≠ name)
      parts := s.files.parts.filter fun (c, index) => c.start + index ≠ name } d ∧ c.start ≤ d.start := by
    have keep : ∀ c, s.files.Complete c → name < c.start → Files.Complete {
        writes := s.files.writes.filter (·.first ≠ name)
        parts := s.files.parts.filter fun (c, index) => c.start + index ≠ name } c := by
      intro c complete less
      refine complete.imp_right fun ⟨positive, all⟩ => ⟨positive, fun index less' => List.mem_filter.2 ⟨all index less', ?_⟩⟩
      simp; omega
    intro c complete'
    by_cases later : c.start ≤ last.start
    · exact ⟨last, keep last complete less, later⟩
    · exact ⟨c, keep c complete' (by omega), Nat.le_refl _⟩
  refine { inv with processes := inv.others rfl rfl (fun _ h => h) fun _ h => h
                    storedParts := fun part member => ?_, files := ⟨fun file member => ?_, fun part member => ?_⟩
                    names := fun a ha b hb => ?_, present := fun file member => ?_, deletions := fun other member => ?_ }
  · have ⟨sent, there⟩ := inv.storedParts part member
    refine ⟨sent, ?_⟩
    by_cases same : part.1.start + part.2 = name
    · obtain ⟨d, complete, _⟩ := still last complete
      exact .inr ⟨d, complete, by omega⟩
    · refine there.imp (fun held => List.mem_filter.2 ⟨held, by simpa using same⟩) fun ⟨c, complete, less⟩ => ?_
      have ⟨d, complete, more⟩ := still c complete; exact ⟨d, complete, by omega⟩
  · exact inv.files.1 file (List.mem_filter.1 member).1
  · exact inv.files.2 part (List.mem_filter.1 member).1
  · exact inv.names a (List.mem_filter.1 ha).1 b (List.mem_filter.1 hb).1
  · by_cases same : file.first = name
    · obtain ⟨d, complete, _⟩ := still last complete
      exact .inr ⟨fun opening => deletable.2 file member opening same, d, complete, by omega⟩
    · refine (inv.present file member).imp (fun held => List.mem_filter.2 ⟨held, by simpa using same⟩) fun ⟨write, c, complete, less⟩ => ?_
      have ⟨d, complete, more⟩ := still c complete; exact ⟨write, d, complete, by omega⟩
  · have ⟨deletable, c, complete, less⟩ := inv.deletions other member
    have ⟨d, complete, more⟩ := still c complete; exact ⟨deletable, d, complete, by omega⟩

/-! ## Changes of what a process knows -/

theorem isOpening_iff {file : File} : (decide ¬ (file.first = file.last ∧ file.batches = [])) = true ↔ ¬ file.isOpening := by
  simp only [decide_eq_true_eq]; exact Iff.rfl

theorem Invariant.opened (inv : Invariant code s) {name : Nat} {c : Compaction} {writes : List File} (free : s.processes id = none)
    (stored : ⟨name, name, [], id⟩ ∈ s.stored.writes) (next : s.files.next = name + 1) (read : s.files.Read c writes) :
    Invariant code (s.set id {
        log := c.log ++ (historyOf (batchesOf writes)).log, durable := name, pending := [], position := name, compacted := c.last
        names := (s.files.writes.filter fun file => ¬ (file.first = file.last ∧ file.batches = [])).map (·.first) ++
          s.files.parts.map fun (c, index) => c.start + index }) := by
  have last : name = lastOf s.chain := by have := inv.next; omega
  have member : ⟨name, name, [], id⟩ ∈ s.chain := (inv.stored _ stored).resolve_right fun ⟨_, less, _⟩ => by simp only at less; omega
  obtain ⟨before, equal, compacted, keeps⟩ := inv.read read
  have chain := equal ▸ inv.chain
  have less := (chain_after chain).2.2
  rw [← equal, compacted, ← last] at less
  have log : s.history.log = (historyOf (batchesOf before)).log ++ (historyOf (batchesOf writes)).log := by
    rw [State.history, equal, batchesOf_append, historyOf_append, log_append]
  have early : ∀ event ∈ (historyOf (batchesOf before)).log, event.2 ≤ c.last := fun event member => by
    rw [← compacted]; exact known_bounds chain (List.prefix_append ..) member
  have late : ∀ event ∈ (historyOf (batchesOf writes)).log, c.last < event.2 := by
    intro event member
    obtain ⟨o, held, first, _⟩ := mem_events member
    have := (chain_after chain).2.1 o held; omega
  refine inv.set (known := s.chain) ?_ fun old _ held => by rw [free] at held; cases held
  constructor
  · exact List.prefix_refl _
  · exact last
  · refine ⟨c.log, ?_, ?_⟩
    · show _ = c.log ++ s.history.log.filter (c.last < ·.2)
      have none : (historyOf (batchesOf before)).log.filter (c.last < ·.2) = [] := by
        rw [List.filter_eq_nil_iff]; intro event member; have := early event member; simp; omega
      have all : (historyOf (batchesOf writes)).log.filter (c.last < ·.2) = (historyOf (batchesOf writes)).log := by
        rw [List.filter_eq_self]; intro event member; simpa using late event member
      rw [log, List.filter_append, none, all, List.nil_append]
    · show Keeps (upto c.last s.history.log) c.log
      rw [log, upto_later late, upto_all early]; exact keeps
  · exact less
  · trivial
  · exact Nat.le_refl _
  · intro file write; cases write
  · obtain ⟨files, after, split⟩ := List.append_of_mem member
    have split' : s.chain = (files ++ [⟨name, name, [], id⟩]) ++ after := by simp [split]
    cases after with
    | nil => exact ⟨⟨name, name, [], id⟩, by rw [split]; simp, rfl⟩
    | cons other after =>
      have first := (chain_after (split' ▸ inv.chain)).1 other (by simp)
      have := (chain_bounds inv.chain).1 other (by rw [split]; simp)
      rw [lastOf_append] at first; simp only at first; omega
  · intro file member; simp at member
  · intro _; simpa [Process.history, State.history] using inv.valid
  · intro n member
    rcases List.mem_append.1 member with member | member
    · obtain ⟨file, held, rfl⟩ := List.mem_map.1 member
      have ⟨held, write⟩ := List.mem_filter.1 held
      have write := isOpening_iff.1 write
      exact deletable_write inv.chain ((inv.stored file (inv.files.1 file held)).resolve_right fun h => write h.1) write
    · obtain ⟨⟨d, index⟩, held, rfl⟩ := List.mem_map.1 member
      have ⟨right, less⟩ := inv.parts _ (inv.storedParts _ (inv.files.2 _ held)).1
      exact right.deletable inv.chain less
  · intro _ _ reserved; cases reserved
  · intro _ running; cases running
  · intro page member; cases member
  · intro ordered member; cases member

/-- A process finds that its write is stored. -/
theorem Process.Invariant.created {known : List File} (inv : process.Invariant code s id known) (chain : Chain s.chain) (valid : Valid code s.history)
    {file : File} (write : process.write = some file) (stored : file ∈ s.chain) : (process.created file).Invariant code s id (known ++ [file]) := by
  obtain ⟨_, sender, continues, opened, position, more, pending, follows⟩ := inv.write file write
  obtain ⟨rest, files⟩ := chain_next chain inv.isPrefix stored (inv.durable ▸ continues.1)
  have files' : s.chain = (known ++ [file]) ++ rest := by simp [files]
  have pending' : process.pending.drop file.batches.length = more := by rw [pending]; simp
  have history : (process.created file).history (known ++ [file]) = process.history known := by
    simp [Process.history, Process.created, batchesOf, pending]
  have log : (historyOf (batchesOf (known ++ [file]))).log = (historyOf (batchesOf known)).log ++ (historyOf file.batches).log := by
    simp [batchesOf, historyOf_append, log_append]
  have bounds := continues_bounds continues
  have compacted := inv.compacted
  have late : ∀ event ∈ (historyOf file.batches).log, process.durable < event.2 := by
    intro event member
    obtain ⟨o, held, first, _⟩ := mem_events member
    have := (bounds.2.2 o held).1; omega
  constructor
  · exact ⟨rest, files'.symm⟩
  · simp [Process.created, lastOf_append]
  · obtain ⟨kept, equal, keeps⟩ := inv.log
    refine ⟨kept, ?_, ?_⟩
    · show process.log ++ _ = kept ++ List.filter (process.compacted < ·.2) _
      rw [log, List.filter_append, ← List.append_assoc, ← equal, List.filter_eq_self.2]
      intro event member; have := late event member; simp; omega
    · show Keeps (upto process.compacted _) kept
      rw [log, upto_later]
      · exact keeps
      · intro event member; have := late event member; omega
  · show process.compacted ≤ file.last; omega
  · show Follows file.last (process.pending.drop _); rw [pending']; exact follows
  · show endOf file.last (process.pending.drop _) ≤ process.position
    rw [pending']
    have less := inv.position
    rw [pending, endOf_append] at less
    unfold endOf at less ⊢
    cases last : more.getLast? with
    | none => exact position
    | some => simpa [last] using less
  · intro other write'; cases write'
  · exact ⟨file, by simp, sender⟩
  · intro other member same opening
    have other_ : other ∈ rest := by rw [files'] at member; simpa using member
    have := inv.unknown other (by rw [files]; simp [other_]) same opening
    rw [write] at this
    cases this
    have := (chain_after (files' ▸ chain)).1 file other_
    rw [lastOf_append] at this; omega
  · intro current
    rw [history]
    refine inv.valid (.inr ⟨file, write, ?_⟩)
    rcases current with whole | ⟨_, write', _⟩
    · exact whole
    · cases write'
  · intro name member
    rcases List.mem_cons.1 member with rfl | member
    · exact deletable_write chain stored opened
    · exact inv.names name member
  · intro start last reserved
    have ⟨after, less, other, held, rest⟩ := inv.reserved start last reserved
    refine ⟨after, less, other, .inl ?_, rest⟩
    rcases held with held | held
    · exact List.mem_append_left _ held
    · rw [write] at held; cases held; simp
  · exact inv.running
  · intro page member
    have ⟨less, shows⟩ := inv.pages page member
    refine ⟨less, ?_⟩
    rw [history]
    refine ⟨shows.1, fun event member expired => ?_, shows.2.2⟩
    have ⟨held, ended⟩ := shows.2.1 event member expired
    rw [log]
    refine ⟨List.mem_append_left _ held, fun h => ended (isCurrent_append (log ▸ known_sorted valid ⟨rest, files'.symm⟩) held h)⟩
  · intro ordered member
    have := inv.replies ordered member
    unfold Ordered.Invariant at this ⊢
    rw [history]
    have equal : batchesOf (known ++ [file]) ++ (process.created file).pending = batchesOf known ++ process.pending := by
      simp [Process.created, batchesOf, pending]
    rw [equal]; exact this

/-- What a process has ordered remains so when its history grows. -/
theorem Ordered.Invariant.mono {ordered : Ordered} {known known' : List File} (inv : ordered.Invariant code s process known) {s' : State}
    {process' : Process} {rest : List Ordered} (batches : ∀ batch ∈ s.batches, batch ∈ s'.batches)
    (pages : ∀ page ∈ process.pages, page ∈ process'.pages) (position : process.position ≤ process'.position)
    (history : batchesOf known' ++ process'.pending = batchesOf known ++ process.pending ++ rest)
    (later : ∀ o ∈ rest, process.position < o.position) : ordered.Invariant code s' process' known' := by
  have equal : process'.history known' = process.history known ++ historyOf rest := by
    rw [Process.history, history, historyOf_append]; rfl
  unfold Ordered.Invariant at inv ⊢
  split at inv
  · rename_i empty
    rw [ite_eq_left empty, equal, log_append]
    obtain ⟨has, less, between, quiet⟩ := inv
    refine ⟨has.imp (batches _) (·.mono pages), by omega, ?_, ?_⟩
    · intro entry member
      rcases List.mem_append.1 member with member | member
      · exact between entry member
      · obtain ⟨o, held, rfl⟩ := List.mem_map.1 member
        have := later o held; intro less'; simp only [Ordered.entry] at less'; omega
    · intro event member
      rcases List.mem_append.1 member with member | member
      · exact quiet event member
      · obtain ⟨o, held, first, _⟩ := mem_events member
        have := later o held; intro _ less'; omega
  · rename_i nonempty
    rw [ite_eq_right nonempty, history]; exact List.mem_append_left _ inv

/-- A process begins to write its first batches. It can reserve the positions up to `last`. -/
theorem Invariant.write (inv : Invariant code s) (held : s.processes id = some process) (idle : process.write = none)
    {count last position : Nat} {reserved : Option (Nat × Nat)} {file : File} (equal : file = process.file id count last)
    (less : process.durable < last) (enough : endOf process.durable (process.pending.take count) ≤ last)
    (opened : ¬ file.isOpening) (atMost : last ≤ position) (more : process.position ≤ position)
    (rest : Follows last (process.pending.drop count))
    (names : reserved = process.reserved ∨ ∃ start, reserved = some (start, last) ∧ process.durable < start) :
    Invariant code { s.set id { process with write := some file, position := position, reserved := reserved } with
      requests := { s.requests with writes := file :: s.requests.writes } } := by
  obtain ⟨known, inv'⟩ := inv.processes id process held
  have parts := List.take_append_drop count process.pending
  have follows := inv'.pending
  rw [← parts, follows_append] at follows
  have continues : file.Continues process.durable := by subst equal; exact ⟨rfl, less, follows.1, enough⟩
  have ⟨_, name, first⟩ : file.batches = process.pending.take count ∧ file.process = id ∧ file.last = last := by subst equal; exact ⟨rfl, rfl, rfl⟩
  refine inv.send (known := known) name rfl (fun old held' => by rw [held] at held'; cases held'; exact idle) ?_ ?_ ?_
  · constructor
    · exact inv'.isPrefix
    · exact inv'.durable
    · exact inv'.log
    · exact inv'.compacted
    · exact inv'.pending
    · exact Nat.le_trans inv'.position more
    · intro file' write; cases write
      exact ⟨by simp, name, continues, opened, first ▸ atMost, process.pending.drop count, by simp_all, first ▸ rest⟩
    · exact inv'.last
    · intro other member same opening
      have := inv'.unknown other member same opening; simp [idle] at this
    · intro current
      rcases current with files | ⟨file', write, files⟩
      · exact inv'.valid (.inl files)
      · cases write
        have member : file ∈ s.chain := by rw [files]; simp
        have := inv'.own inv.chain member continues.1 opened; simp [idle] at this
    · exact inv'.names
    · intro start last' same
      rcases names with equal' | ⟨start', equal', after⟩
      · have ⟨after, less, other, held, rest⟩ := inv'.reserved start last' (equal' ▸ same)
        exact ⟨after, Nat.le_trans less more, other, .inl (held.resolve_right (by simp [idle])), rest⟩
      · simp only [equal', Option.some.injEq, Prod.mk.injEq] at same
        obtain ⟨rfl, rfl⟩ := same
        have := inv'.compacted
        exact ⟨show process.compacted ≤ last by omega, atMost, file, .inr rfl, by rw [continues.1]; exact after, first⟩
    · exact inv'.running
    · exact fun page member => ⟨Nat.le_trans (inv'.pages page member).1 more, (inv'.pages page member).2⟩
    · intro ordered member
      exact (inv'.replies ordered member).mono (rest := []) (fun _ h => h) (fun _ h => h) more (by simp) (by simp)
  · intro other member name' opening
    have := inv'.own inv.chain member (name'.trans continues.1) opening; simp [idle] at this
  · refine (inv'.free inv.chain).imp (fun ⟨other, member, same⟩ => ⟨other, member, same.trans continues.1.symm⟩) fun files => ?_
    refine ⟨by rw [files, ← inv'.durable]; exact continues, ?_⟩
    have valid := inv'.valid (.inl files)
    have : process.history known = (s.history ++ historyOf file.batches) ++ historyOf (process.pending.drop count) := by
      have batches : file.batches = process.pending.take count := by assumption
      rw [batches, List.append_assoc, ← historyOf_append, parts, Process.history, historyOf_append, State.history, files]
    exact valid_prefix (this ▸ valid)

/-- A compaction keeps enough of what the process knows. -/
theorem Process.Invariant.compact {known : List File} (inv : process.Invariant code s id known) (chain : Chain s.chain)
    (valid : Valid code s.history) {c : Compaction} (reserved : ∃ start, process.reserved = some (start, c.last) ∧ start < c.start)
    (durable : c.last ≤ process.durable) (positive : 0 < c.count) (names : c.start + c.count ≤ c.last + 1)
    (keeps : Keeps (upto c.last process.log) c.log) : c.Invariant s.chain ∧ (process.compact c).Invariant code s id known := by
  obtain ⟨start, reserved, first⟩ := reserved
  obtain ⟨after, _, file, member, start', last⟩ := inv.reserved start c.last reserved
  have member := member.resolve_right fun write => by
    obtain ⟨_, _, continues, _⟩ := inv.write file write
    have := (continues_bounds continues); omega
  obtain ⟨kept, equal, keeps'⟩ := inv.log
  have sorted := known_sorted valid inv.isPrefix
  -- What was kept at the last compaction, and everything since then.
  have before : Keeps (upto c.last (historyOf (batchesOf known)).log) (upto c.last process.log) := by
    rw [equal, upto_append]
    conv => arg 1; rw [split_at sorted process.compacted, upto_append]
    rw [upto_all (log := kept), upto_all (log := upto process.compacted _)]
    · exact keeps_append keeps' _
    · intro event member; have := (mem_upto.1 member).2; omega
    · intro event member; have := (mem_upto.1 (keeps'.1.subset member)).2; omega
  have right := keeps_trans before keeps
  have later : process.log.filter (c.last < ·.2) = (historyOf (batchesOf known)).log.filter (c.last < ·.2) := by
    rw [equal, List.filter_append, List.filter_eq_nil_iff (l := kept) |>.2, List.nil_append, List.filter_filter]
    · refine List.filter_congr fun event _ => ?_; simp; omega
    · intro event member; have := (mem_upto.1 (keeps'.1.subset member)).2; simp; omega
  have compaction : c.Invariant s.chain := by
    refine ⟨⟨positive, names⟩, ⟨file, inv.isPrefix.subset member, by omega, last⟩, ?_⟩
    obtain ⟨rest, files⟩ := inv.isPrefix
    rw [← files, batchesOf_append, historyOf_append, log_append, upto_later]
    · exact right
    · intro event member
      obtain ⟨o, held, first, _⟩ := mem_events member
      have := (chain_after (files ▸ chain)).2.1 o held; rw [← inv.durable] at this; omega
  refine ⟨compaction, { inv with log := ⟨c.log, ?_, right⟩, compacted := durable, names := ?_, reserved := ?_, running := ?_, replies := ?_ }⟩
  · show c.log ++ _ = c.log ++ _; rw [later]; rfl
  · intro name member
    rcases List.mem_append.1 member with member | member
    · obtain ⟨index, less, rfl⟩ := List.mem_map.1 member
      exact compaction.deletable chain (by simpa using less)
    · exact inv.names name member
  · intro start' last' same
    have ⟨_, less, rest⟩ := inv.reserved start' last' same
    rw [show process.reserved = _ from same] at reserved
    cases reserved; exact ⟨Nat.le_refl _, less, rest⟩
  · intro d running; cases running; exact compaction
  · intro ordered member
    exact (inv.replies ordered member).mono (rest := []) (fun _ h => h) (fun _ h => h) (Nat.le_refl _) (by simp [Process.compact]) (by simp)

/-- The files of a compaction are stored, and what they replace is deleted. -/
theorem Invariant.compacted (inv : Invariant code s) (held : s.processes id = some process) {c : Compaction}
    (running : process.running = some c) (stored : ∀ index < c.count, (c, index) ∈ s.stored.parts) :
    Invariant code { s.set id { process with reserved := none, running := none, names := process.names.filter (c.start ≤ ·) } with
      deletions := process.names.filter (· < c.start) ++ s.deletions } := by
  obtain ⟨known, inv'⟩ := inv.processes id process held
  -- The compaction is complete, or a later one has replaced a part of it.
  have complete : ∃ d, s.files.Complete d ∧ c.start ≤ d.start := by
    by_cases all : ∀ index < c.count, (c, index) ∈ s.files.parts
    · exact ⟨c, .inr ⟨(inv'.running c running).count.1, all⟩, Nat.le_refl _⟩
    · simp only [Classical.not_forall] at all
      obtain ⟨index, less, other⟩ := all
      obtain ⟨d, complete, more⟩ := (inv.storedParts _ (stored index less)).2.resolve_left other
      exact ⟨d, complete, by simp only at more; omega⟩
  have deleted : Invariant code { s with deletions := process.names.filter (· < c.start) ++ s.deletions } := by
    refine { inv with processes := inv.others rfl rfl (fun _ h => h) fun _ h => h, deletions := fun name member => ?_ }
    rcases List.mem_append.1 member with member | member
    · have ⟨member, less⟩ := List.mem_filter.1 member
      obtain ⟨d, complete, more⟩ := complete
      exact ⟨inv'.names name member, d, complete, by simp at less; omega⟩
    · exact inv.deletions name member
  obtain ⟨known, inv'⟩ := deleted.processes id process held
  refine deleted.set (known := known) { inv' with names := ?_, reserved := ?_, running := ?_, replies := ?_ } ?_
  · exact fun name member => inv'.names name (List.mem_filter.1 member).1
  · intro _ _ reserved; cases reserved
  · intro _ running; cases running
  · intro ordered member
    exact (inv'.replies ordered member).mono (rest := []) (fun _ h => h) (fun _ h => h) (Nat.le_refl _) (by simp) (by simp)
  · intro old file held' write; exact .inl (by rw [show s.processes id = _ from held'] at held; cases held; exact write)

/-- A process reads. -/
theorem Process.Invariant.read {known : List File} (inv : process.Invariant code s id known) (chain : Chain s.chain)
    (valid : Valid code s.history) (sorted : (process.history known).log.Sorted) {page : Page} (less : page.position ≤ process.position)
    (log : page.log = upto page.position process.events) (current : page.isCurrent → page.position = process.position) :
    ({ process with pages := page :: process.pages } : Process).Invariant code s id known := by
  refine { inv with pages := fun other member => ?_, replies := fun ordered member => ?_ }
  · rcases List.mem_cons.1 member with rfl | member
    · refine ⟨less, ?_, fun event member expired => ?_, fun h => ?_⟩
      · show other.log = (upto other.position (process.history known).log).filter _
        have sub : other.log.Sublist (upto other.position (process.history known).log) := by
          rw [log]; exact (inv.keeps_events valid).1.filter _
        conv => lhs; rw [sublist_filter sub (sorted_sublist List.filter_sublist sorted)]
        refine List.filter_congr fun event member => ?_
        have expired := Page.mem_expired (page := other) (position := event.2)
        have := (mem_upto.1 member).2
        by_cases held : event.2 ∈ other.log.map (·.2) <;> simp only [held, expired, this] <;> decide
      · have ⟨less, other⟩ := Page.mem_expired.1 expired
        refine (inv.missing valid member fun held => other (List.mem_map.2 ⟨event, ?_, rfl⟩)).2
        rw [log]; exact mem_upto.2 ⟨held, less⟩
      · show Keeps (upto other.position (process.history known).log) other.log ∧ Between other.position (process.history known)
        rw [log, current h, upto_all fun event member => inv.event_bounds chain member, upto_all fun event member =>
          inv.event_bounds chain ((inv.keeps_events valid).1.subset member)]
        exact ⟨inv.keeps_events valid, inv.entry_bounds chain⟩
    · exact inv.pages other member
  · exact (inv.replies ordered member).mono (rest := []) (fun _ h => h) (fun _ h => List.mem_cons_of_mem _ h) (Nat.le_refl _)
      (by simp) (by simp)

/-- The history of a process is sorted, also if another process has continued the chain differently. -/
theorem Process.Invariant.sorted {known : List File} (inv : process.Invariant code s id known) (valid : Valid code s.history)
    (chain : Chain s.chain) : (process.history known).log.Sorted := by
  have pending : ∀ last batches, Follows last batches → (historyOf batches).log.Sorted ∧ ∀ event ∈ (historyOf batches).log, last < event.2 := by
    intro last batches follows
    induction batches generalizing last with
    | nil => exact ⟨.nil, by simp [historyOf, History.log]⟩
    | cons o batches ih =>
      have ⟨first, nonempty, follows⟩ := follows
      have ⟨sorted, later⟩ := ih _ follows
      have single : (historyOf (o :: batches)).log = (historyOf [o]).log ++ (historyOf batches).log := by
        rw [← log_append, ← historyOf_append]; rfl
      rw [single]
      refine ⟨sorted_append.2 ⟨?_, sorted, fun a ha b hb => ?_⟩, fun event member => ?_⟩
      · have := sorted_zipIdx o.batch.events o.position
        simpa [Log.Sorted, historyOf, History.log, Ordered.entry] using this
      · have := mem_ordered ha; have := later b hb; omega
      · rcases List.mem_append.1 member with member | member
        · have := mem_ordered member; omega
        · have := later event member; have := List.length_pos_iff.2 nonempty
          have : o.position ≤ o.last := by unfold Ordered.last; omega
          omega
  have ⟨sorted, later⟩ := pending _ _ inv.pending
  rw [Process.history_log]
  refine sorted_append.2 ⟨known_sorted valid inv.isPrefix, sorted, fun a ha b hb => ?_⟩
  have := known_bounds chain inv.isPrefix ha; rw [← inv.durable] at this; have := later b hb; omega

/-- A page of the storage shows the same to a process that knows the whole chain. -/
theorem Invariant.shows (inv : Invariant code s) {known : List File} (inv' : process.Invariant code s id known)
    (current : process.IsCurrent known s.chain) {page : Page} (received : page ∈ s.pages) :
    page.Shows (process.history known) s.history := by
  obtain ⟨rest, batches, later⟩ := inv'.current current
  have ⟨less, shows⟩ := inv.pages page received
  rw [Process.history, batches, historyOf_append]
  have := shows.later (rest := historyOf rest) (more := []) (fun entry member => ?_) (by rw [List.append_nil]; exact sorted inv.valid)
  · rwa [List.append_nil] at this
  · obtain ⟨o, held, rfl⟩ := List.mem_map.1 member; exact Nat.lt_of_le_of_lt less (later o held)

/-- A process orders a batch that does not conflict with what it has. -/
theorem Invariant.append (inv : Invariant code s) {known : List File} (inv' : process.Invariant code s id known) {batch : Batch}
    (known_ : s.has code process batch) (accepts : process.accepts batch) : (process.append batch).Invariant code s id known := by
  -- What the process does not have anymore is older than what the batch was computed from.
  have quiet : ∀ event ∈ (process.history known).log, batch.after < event.2 → ¬ batch.Conflicts event.1.key := by
    intro event member less
    by_cases held : event ∈ process.events
    · exact accepts.2 event held less
    · have := (inv'.missing inv.valid member held).1; have := accepts.1; omega
  have ⟨rest, batches, later, position⟩ : ∃ rest, (process.append batch).pending = process.pending ++ rest ∧
      (∀ o ∈ rest, process.position < o.position) ∧ process.position ≤ (process.append batch).position := by
    by_cases empty : batch.events = []
    · exact ⟨[], by simp [Process.append, empty], by simp, by simp [Process.append]⟩
    · exact ⟨[⟨process.position + 1, batch⟩], by simp [Process.append, empty], by simp, by simp [Process.append]⟩
  have history : (process.append batch).history known = process.history known ++ historyOf rest := by
    simp only [Process.history, batches, ← List.append_assoc, historyOf_append]
  constructor
  · exact inv'.isPrefix
  · exact inv'.durable
  · exact inv'.log
  · exact inv'.compacted
  · show Follows process.durable (process.append batch).pending
    by_cases empty : batch.events = []
    · simp only [Process.append, empty, ite_true]; exact inv'.pending
    · simp only [Process.append, empty, ite_false]
      exact follows_append.2 ⟨inv'.pending, Nat.lt_succ_of_le inv'.position, empty, trivial⟩
  · show endOf process.durable (process.append batch).pending ≤ _
    by_cases empty : batch.events = []
    · simp only [Process.append, empty, ite_true]; exact inv'.position
    · simp only [Process.append, empty, ite_false, endOf, List.getLast?_append, List.getLast?_singleton, Option.some_or, Option.map_some,
        Option.getD_some, Ordered.last]; omega
  · intro file write
    obtain ⟨sent, sender, continues, opening, less, more, pending, follows⟩ := inv'.write file write
    refine ⟨sent, sender, continues, opening, Nat.le_trans less position, more ++ rest, by rw [batches, pending, List.append_assoc], ?_⟩
    refine follows_append.2 ⟨follows, ?_⟩
    have last : endOf file.last more ≤ process.position := by
      have less' := inv'.position
      rw [pending, endOf_append] at less'
      unfold endOf at less' ⊢
      cases last : more.getLast? with
      | none => exact less
      | some => simpa [last] using less'
    by_cases empty : batch.events = []
    · have : rest = [] := by simpa [Process.append, empty] using batches
      rw [this]; trivial
    · have : rest = [⟨process.position + 1, batch⟩] := by simpa [Process.append, empty, eq_comm] using batches
      rw [this]; exact ⟨Nat.lt_succ_of_le last, empty, trivial⟩
  · exact inv'.last
  · exact inv'.unknown
  · intro current
    have valid := inv'.valid current
    by_cases empty : batch.events = []
    · have : rest = [] := by simpa [Process.append, empty] using batches
      rw [history, this]; simpa [historyOf] using valid
    · have : rest = [⟨process.position + 1, batch⟩] := by simpa [Process.append, empty, eq_comm] using batches
      rw [history, this, historyOf_single, valid_append]
      refine ⟨valid, ?_, fun event member => Nat.lt_succ_of_le (inv'.event_bounds inv.chain member)⟩
      rcases known_ with sent | sent
      · obtain ⟨page, next, value, computed⟩ := inv.batches batch sent
        have isPrefix : s.history <+: process.history known := by
          obtain ⟨rest, batches, _⟩ := inv'.current current
          exact ⟨historyOf rest, by rw [Process.history, batches, historyOf_append]; rfl⟩
        exact (computed_run valid computed (fun page received _ => inv.shows inv' current received)
          (fun _ _ _ => computed.fromNext.1.shows valid fun _ => inv.shows inv' current) isPrefix quiet).symm
      · have isPrefix : historyOf (batchesOf known) <+: process.history known := ⟨historyOf process.pending, by rw [Process.history, historyOf_append]⟩
        obtain ⟨page, next, value, computed⟩ := sent (.inr ⟨_, _, valid, isPrefix, fun page read => (inv'.pages page read).2⟩)
        exact (computed_run valid computed (fun page read _ => (inv'.pages page read).2)
          (fun _ _ _ => computed.fromNext.1.shows valid fun page read => (inv'.pages page read).2) isPrefix quiet).symm
  · exact inv'.names
  · intro start last reserved
    have ⟨after, less, rest⟩ := inv'.reserved start last reserved
    exact ⟨after, Nat.le_trans less position, rest⟩
  · exact inv'.running
  · intro page member
    have ⟨less, shows⟩ := inv'.pages page member
    refine ⟨Nat.le_trans less position, ?_⟩
    rw [history]
    have := shows.later (rest := historyOf rest) (more := []) (fun entry member => ?_)
      (by rw [List.append_nil]; exact known_sorted inv.valid inv'.isPrefix)
    · rwa [List.append_nil] at this
    · obtain ⟨o, held, rfl⟩ := List.mem_map.1 member; exact Nat.lt_of_le_of_lt less (later o held)
  · intro ordered member
    rcases List.mem_cons.1 member with rfl | member
    · unfold Ordered.Invariant
      by_cases empty : batch.events = []
      · have none : rest = [] := by simpa [Process.append, empty] using batches
        have last : Ordered.last ⟨process.position + 1, batch⟩ = process.position := by simp [Ordered.last, empty]
        rw [ite_eq_left empty, history, none, last]
        simp only [historyOf, List.map_nil, List.append_nil]
        exact ⟨known_, position, inv'.entry_bounds inv.chain, fun event member less _ => quiet event member less⟩
      · rw [ite_eq_right empty]
        exact List.mem_append_right _ (by simp [Process.append, empty])
    · exact (inv'.replies ordered member).mono (fun _ h => h) (fun _ h => h) position (by rw [batches, List.append_assoc]) later

/-- An acknowledged batch without events has read what the history has up to its position. -/
theorem Invariant.reply (inv : Invariant code s) {known : List File} (inv' : process.Invariant code s id known) {ordered : Ordered}
    (member : ordered ∈ process.replies) (durable : ordered.last ≤ process.durable) (empty : ordered.batch.events = [])
    (last : ordered.batch.last ≤ ordered.last) :
    ordered.batch.transaction.run code (upto ordered.last s.history.log) = [] := by
  have replies := inv'.replies ordered member
  unfold Ordered.Invariant at replies
  rw [ite_eq_left empty] at replies
  obtain ⟨has, _, between, quiet⟩ := replies
  obtain ⟨rest, files⟩ := inv'.isPrefix
  have history : s.history = historyOf (batchesOf known) ++ historyOf (batchesOf rest) := by
    rw [State.history, ← files, batchesOf_append, historyOf_append]
  have later : ∀ entry ∈ historyOf (batchesOf rest), ordered.last < entry.position := fun entry member => by
    have := known_later inv.chain files entry member; rw [← inv'.durable] at this; omega
  have between' : Between ordered.last s.history := by
    rw [history]
    intro entry member
    rcases List.mem_append.1 member with member | member
    · exact between entry (by rw [Process.history, historyOf_append]; exact List.mem_append_left _ member)
    · intro less; have := later entry member; omega
  obtain ⟨before, after, equal, log, after'⟩ := split_entries inv.valid between'
  have valid := valid_prefix (equal ▸ inv.valid)
  -- The pages that the batch uses show the beginning of the history up to the position.
  have shorter : ∀ page : Page, ordered.batch.Uses page → page.Shows s.history s.history → page.Shows before before := by
    intro page uses shows
    have less : page.position ≤ ordered.last := Nat.le_trans uses.2.2 last
    have logs : upto page.position before.log = upto page.position s.history.log := by
      rw [equal, log_append, upto_later fun event member => Nat.lt_of_le_of_lt less (after' event member)]
    have ⟨keeps, inside⟩ := shows.2.2 uses.1
    have sorted' := sorted valid
    refine ⟨by rw [logs]; exact shows.1, fun event member expired => ⟨member, fun current => ?_⟩, fun _ => ⟨by rw [logs]; exact keeps, fun entry member => ?_⟩⟩
    · have ⟨less', other⟩ := Page.mem_expired.1 expired
      have early : event ∈ upto page.position before.log := mem_upto.2 ⟨member, less'⟩
      have now : (upto page.position before.log).isCurrent event.1 event.2 := by
        refine isCurrent_append (b := before.log.filter (page.position < ·.2)) ?_ early ?_ <;> rw [← split_at sorted']
        · exact sorted'
        · exact current
      exact other (List.mem_map.2 ⟨event, keeps_mem (sorted_sublist List.filter_sublist sorted') (show Keeps (upto page.position before.log) page.log by rw [logs]; exact keeps) early now, rfl⟩)
    · exact inside entry (by rw [equal]; exact List.mem_append_left _ member)
  have quiet : ∀ event ∈ before.log, ordered.batch.after < event.2 → ¬ ordered.batch.Conflicts event.1.key := by
    intro event member less
    rw [log] at member
    have ⟨member, less'⟩ := mem_upto.1 member
    refine quiet event ?_ less less'
    rw [Process.history_log]
    rw [history, log_append] at member
    refine List.mem_append_left _ ((List.mem_append.1 member).resolve_right fun member => ?_)
    obtain ⟨o, held, first, _⟩ := mem_events member
    have := later o.entry (List.mem_map.2 ⟨o, held, rfl⟩); simp only [Ordered.entry] at this; omega
  rw [← log, ← empty]
  rcases has with sent | sent
  · obtain ⟨page, next, value, computed⟩ := inv.batches _ sent
    obtain ⟨name, request, expired, transaction⟩ := computed.isEmpty empty
    refine computed_run valid computed (fun page received uses => shorter page uses (inv.pages page received).2) (fun _ _ other => ?_)
      (List.prefix_refl _) quiet
    rw [transaction] at other; cases other
  · obtain ⟨page, next, value, computed⟩ := sent (.inl empty)
    obtain ⟨name, request, expired, transaction⟩ := computed.isEmpty empty
    refine computed_run valid computed (fun page read uses => shorter page uses ?_) (fun _ _ other => ?_) (List.prefix_refl _) quiet
    · have shows := (Process.history_append ▸ (inv'.pages page read).2).earlier (page := page) (rest := historyOf process.pending) (by
        intro entry member
        have := inv'.pending_later entry member; have := uses.2.2; omega)
      have := shows.later (rest := historyOf (batchesOf rest)) (more := historyOf (batchesOf rest)) (fun entry member => by
        have := later entry member; have := uses.2.2; omega) (history ▸ sorted inv.valid)
      rwa [← history] at this
    · rw [transaction] at other; cases other

/-- What the process has of a page that is durable is what the storage has. -/
theorem Invariant.page (inv : Invariant code s) {known : List File} (inv' : process.Invariant code s id known) {page : Page}
    (member : page ∈ process.pages) (durable : page.position ≤ process.durable) : page.Shows s.history s.history := by
  obtain ⟨rest, files⟩ := inv'.isPrefix
  have history : s.history = historyOf (batchesOf known) ++ historyOf (batchesOf rest) := by
    rw [State.history, ← files, batchesOf_append, historyOf_append]
  have shows := (Process.history_append ▸ (inv'.pages page member).2).earlier (rest := historyOf process.pending) fun entry member =>
    Nat.lt_of_le_of_lt durable (inv'.pending_later entry member)
  rw [history]
  refine shows.later (fun entry member => ?_) (history ▸ sorted inv.valid)
  have := known_later inv.chain files entry member; rw [← inv'.durable] at this; omega

theorem Invariant.step {s' : State} (inv : Invariant code s) (step : Step code s s') : Invariant code s' := by
  cases step with
  | opening id file equal =>
    subst equal
    refine { inv with processes := inv.others rfl rfl (fun _ h => List.mem_cons_of_mem _ h) fun _ h => h
                      requests := fun other sent => ?_, same := fun other sent => ?_ }
    · rcases List.mem_cons.1 sent with rfl | sent
      · refine .inr ⟨⟨inv.next, Nat.le_refl _, trivial, ?_⟩, show Valid code (s.history ++ []) by rw [List.append_nil]; exact inv.valid, fun write => absurd ⟨rfl, rfl⟩ write⟩
        simp [endOf, inv.next]
      · exact inv.requests other sent
    · rcases List.mem_cons.1 sent with rfl | sent
      · exact fun _ _ _ write => absurd ⟨rfl, rfl⟩ write
      · exact inv.same other sent
  | opened id name c writes free stored next read => exact inv.opened free stored next read
  | create file sent free => exact inv.create sent free
  | put part sent => exact inv.put sent
  | delete name sent => exact inv.delete sent
  | created id process file held write stored =>
    obtain ⟨known, inv'⟩ := inv.processes id process held
    have member := (inv.stored file stored).resolve_right fun h => (inv'.write file write).2.2.2.1 h.1
    refine inv.set (inv'.created inv.chain inv.valid write member) fun old file' held' write' => .inr ?_
    rw [held] at held'; cases held'; rw [write] at write'; cases write'
    exact ⟨file, member, rfl⟩
  | «exists» id process file other held write stored name opening =>
    obtain ⟨known, inv'⟩ := inv.processes id process held
    have member := (inv.stored other (inv.files.1 other stored)).resolve_right fun h => opening h.1
    have := inv'.own inv.chain member (name.trans (inv'.write file write).2.2.1.1) opening
    rw [write] at this; cases this
    refine inv.set (inv'.created inv.chain inv.valid write member) fun old file' held' write' => .inr ?_
    rw [held] at held'; cases held'; rw [write] at write'; cases write'
    exact ⟨_, member, rfl⟩
  | write id process count file held idle positive nonempty equal =>
    obtain ⟨known, inv'⟩ := inv.processes id process held
    have taken : process.pending.take count ≠ [] := by simp [nonempty]; omega
    have follows := inv'.pending
    rw [← List.take_append_drop count process.pending, follows_append] at follows
    have last : (((process.pending.take count).getLast?.map (·.last)).getD 0) = endOf process.durable (process.pending.take count) := by
      unfold endOf
      cases h : (process.pending.take count).getLast? with
      | none => exact absurd (List.getLast?_eq_none_iff.1 h) taken
      | some => rfl
    rw [last] at equal
    obtain ⟨o, member⟩ := List.exists_mem_of_ne_nil _ taken
    have := (follows_bounds follows.1).2 o member
    refine inv.write held idle equal (by omega) (Nat.le_refl _) (fun opening => taken (by subst equal; exact opening.2)) ?_
      (Nat.le_refl _) follows.2 (.inl rfl)
    refine Nat.le_trans ?_ inv'.position
    conv => rhs; rw [← List.take_append_drop count process.pending, endOf_append]
    exact (follows_bounds follows.2).1
  | reserve id process start last file held idle _ after more less equal =>
    obtain ⟨known, inv'⟩ := inv.processes id process held
    have := inv'.position
    refine inv.write held idle equal (by omega) (by rw [List.take_length]; omega) (fun opening => ?_) (Nat.le_refl _) (by omega)
      (by simp [Follows]) (.inr ⟨start, rfl, after⟩)
    subst equal
    have : process.durable + 1 = last := opening.1; omega
  | compact id process c held _ reserved durable positive names keeps =>
    have parts : Invariant code { s with requests := { s.requests with parts := (List.range c.count).map (c, ·) ++ s.requests.parts } } := by
      obtain ⟨known, inv'⟩ := inv.processes id process held
      have ⟨right, _⟩ := inv'.compact inv.chain inv.valid reserved durable positive names keeps
      refine { inv with processes := inv.others rfl rfl (fun _ h => h) fun _ h => h, parts := fun part member => ?_
                        storedParts := fun part member => ?_ }
      · rcases List.mem_append.1 member with member | member
        · obtain ⟨index, less, rfl⟩ := List.mem_map.1 member
          exact ⟨right, by simpa using less⟩
        · exact inv.parts part member
      · exact ⟨List.mem_append_right _ (inv.storedParts part member).1, (inv.storedParts part member).2⟩
    obtain ⟨known, inv'⟩ := parts.processes id process held
    refine parts.set (inv'.compact parts.chain parts.valid reserved durable positive names keeps).2 fun old file held' write => .inl ?_
    rw [show s.processes id = _ from held'] at held; cases held; exact write
  | compacted id process c held running stored => exact inv.compacted held running stored
  | read id process page held less log current =>
    obtain ⟨known, inv'⟩ := inv.processes id process held
    refine inv.set (inv'.read inv.chain inv.valid (inv'.sorted inv.valid inv.chain) less log current) fun old file held' write => .inl ?_
    rw [held] at held'; cases held'; exact write
  | page id process page held read durable =>
    obtain ⟨known, inv'⟩ := inv.processes id process held
    refine { inv with processes := inv.others rfl rfl (fun _ h => h) fun _ h => h, pages := fun other member => ?_, batches := fun batch member => ?_ }
    · rcases List.mem_cons.1 member with rfl | member
      · refine ⟨?_, inv.page inv' read durable⟩
        obtain ⟨rest, files⟩ := inv'.isPrefix
        have := (chain_after (files ▸ inv.chain)).2.2
        rw [files, ← inv'.durable] at this; exact Nat.le_trans durable this
      · exact inv.pages other member
    · obtain ⟨page, next, value, computed⟩ := inv.batches batch member
      exact ⟨page, next, value, computed.mono fun _ h => List.mem_cons_of_mem _ h⟩
  | compute batch page next value computed =>
    refine { inv with processes := inv.others rfl rfl (fun _ h => h) fun _ h => List.mem_cons_of_mem _ h, batches := fun other member => ?_ }
    rcases List.mem_cons.1 member with rfl | member
    · exact ⟨page, next, value, computed⟩
    · exact inv.batches other member
  | append id process batch held known accepts =>
    obtain ⟨known', inv'⟩ := inv.processes id process held
    refine inv.set (inv.append inv' known accepts) fun old file held' write => .inl ?_
    rw [held] at held'; cases held'; exact write
  | «repeat» id process ordered held there =>
    obtain ⟨known, inv'⟩ := inv.processes id process held
    have member : ordered ∈ batchesOf known ++ process.pending := by
      rcases there with there | ⟨there, event, within, held⟩
      · exact List.mem_append_right _ there
      · obtain ⟨rest, files⟩ := inv'.isPrefix
        rw [← files, batchesOf_append, List.mem_append] at there
        refine List.mem_append_left _ (there.resolve_right fun later => ?_)
        have := (chain_after (files ▸ inv.chain)).2.1 ordered later
        have := known_bounds inv.chain inv'.isPrefix ((inv'.keeps inv.valid).1.subset held)
        have := mem_ordered within; omega
    refine inv.set (known := known) { inv' with replies := fun other member' => ?_ } fun old file held' write => .inl ?_
    · rcases List.mem_cons.1 member' with rfl | member'
      · unfold Ordered.Invariant
        rw [ite_eq_right (inv'.bounds inv.chain member).2.2.1]; exact member
      · exact (inv'.replies other member').mono (rest := []) (fun _ h => h) (fun _ h => h) (Nat.le_refl _) (by simp) (by simp)
    · rw [held] at held'; cases held'; exact write
  | reply id process ordered held member durable last =>
    obtain ⟨known, inv'⟩ := inv.processes id process held
    refine { inv with processes := inv.others rfl rfl (fun _ h => h) fun _ h => h, replies := fun other member' => ?_ }
    rcases List.mem_cons.1 member' with rfl | member'
    · obtain ⟨rest, files⟩ := inv'.isPrefix
      by_cases empty : other.batch.events = []
      · have := (chain_after (files ▸ inv.chain)).2.2
        rw [files, ← inv'.durable] at this
        exact .inr ⟨empty, Nat.le_trans durable this, inv.reply inv' member durable empty (last empty)⟩
      · have there := inv'.replies other member
        unfold Ordered.Invariant at there
        rw [ite_eq_right empty] at there
        refine .inl ?_
        rw [← files, batchesOf_append]
        refine List.mem_append_left _ ((List.mem_append.1 there).resolve_right fun pending => ?_)
        have := inv'.bounds inv.chain there; have := this.2.2.2.1 pending; omega
    · exact inv.replies other member'

theorem invariant (reachable : Reachable code s) : Invariant code s := by
  induction reachable with
  | start => constructor <;> simp [Chain, Valid, State.history, historyOf, batchesOf]
  | step _ _ _ step ih => exact ih.step step

/-! ## The main theorems -/

theorem refines : Refines code := by
  intro s s' reachable step
  refine ⟨(invariant reachable).valid, ?_, (invariant (.step _ _ reachable step)).valid⟩
  cases step
  case create =>
    unfold State.history
    dsimp only
    split
    · rw [batchesOf_append, historyOf_append]; exact List.prefix_append ..
    · exact List.prefix_refl _
  all_goals exact List.prefix_refl _

theorem readable : Readable code := by
  intro s reachable
  have inv := invariant reachable
  refine ⟨?_, fun c writes read => ?_⟩
  · obtain ⟨c, complete, last⟩ := exists_last s.files
    obtain ⟨_, writes, _, _, _, read⟩ := inv.split complete last
    exact ⟨c, writes, read⟩
  · obtain ⟨before, equal, _, keeps⟩ := inv.read read
    rw [State.history, equal, batchesOf_append, historyOf_append, log_append]
    exact keeps_append keeps _

theorem durable : Durable code := by
  intro s reachable
  have inv := invariant reachable
  refine ⟨fun page member => ?_, fun ordered member => (inv.replies ordered member).imp_right fun h => ⟨h.1, h.2.2⟩⟩
  have ⟨_, same, old, current⟩ := inv.pages page member
  split
  · rename_i h; exact (current h).1
  · exact ⟨same, fun event member expired => (old event member expired).2⟩

end Locket.Protocol
