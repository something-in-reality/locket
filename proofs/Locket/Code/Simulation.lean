import Locket.Code.Append
import Locket.Code.Open

/-!
# Simulation

Each step of the system that runs the code is a step of the protocol, or none.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (Ordered File Files Follows historyOf batchesOf Compaction endOf lastOf)

variable {V : Type} {value : V → Value} {clone : core.clone.Clone V} {code : String → Component}

/-- The files of each compaction. The protocol does not divide its events among them. -/
abbrev Layout (V : Type) := Compaction → List (key_rs.Position × log_rs.File V)

/-- The position that the code returns for a batch is one of its events, or for one without events that before the next one. -/
def IsReply (reply : Protocol.Batch × key_rs.Position) (ordered : Ordered) : Prop :=
  ordered.batch = reply.1 ∧ if ordered.batch.events = [] then reply.2.val = ordered.last else ordered.position ≤ reply.2.val

variable (value) in
/-- The outcome of a write that the caller has not reported. A log that was replaced can have one that it never knows. -/
def IsAction (is_replaced : Bool) (write : Option File) : Option (log_rs.Action V) → Prop
  | some (.Create n file) => ∃ w, write = some w ∧ IsFile value file w ∧ n = file.first
  | some (.Look _) => write = none
  | _ => is_replaced = true ∨ write = none

variable (value) in
/-- A process of the code is one of the protocol. `known` are the batches of the chain, and `sent` the files of compactions that were sent. -/
structure Runs (layout : Layout V) (known : List Ordered) (sent : List (Compaction × Nat)) (p : Process V) (process : Protocol.Process) : Prop where
  log : Represents value known p.log process
  action : IsAction value p.log.is_replaced process.write p.action
  parts : p.parts = process.running.map layout
  running : ∀ c, process.running = some c → (∀ index < c.count, (c, index) ∈ sent) ∧ 0 < c.count ∧
    ∃ start, process.reserved = some (start, c.last) ∧ c.start = start + 1
  pages : p.pages = process.pages
  replies : ∀ reply ∈ p.replies, ∃ ordered ∈ process.replies, IsReply reply ordered

variable (value) in
/-- A state of the system that runs the code stands for a state of the protocol. -/
structure Simulates (layout : Layout V) (t : State V) (s : Protocol.State) : Prop where
  stores : Stores value layout t.files s.files
  layouts : ∀ part ∈ s.requests.parts, IsLayout value part.1 (layout part.1) ∧
    ∀ file ∈ layout part.1, ∀ event ∈ file.2.events.val, tag value event ∈ tags (batchesOf s.chain)
  requests : ∀ request ∈ t.requests, ∃ w ∈ s.requests.writes, w.process = request.1 ∧ IsFile value request.2 w
  parts : ∀ file ∈ t.parts, ∃ part ∈ s.requests.parts, (layout part.1)[part.2]? = some file
  deletions : ∀ n ∈ t.deletions, n.val ∈ s.deletions
  created : ∀ request ∈ t.created, ∃ w ∈ s.stored.writes, w.process = request.1 ∧ IsFile value request.2 w
  stored : ∀ file ∈ t.stored, ∃ part ∈ s.stored.parts, (layout part.1)[part.2]? = some file
  pages : t.pages = s.pages
  batches : t.batches = s.batches
  replies : ∀ reply ∈ t.replies, ∃ ordered ∈ s.replies, IsReply reply ordered
  received : ∀ o, (o ∈ batchesOf s.chain ∨ (∃ w ∈ s.requests.writes, o ∈ w.batches) ∨ ∃ id process, s.processes id = some process ∧ o ∈ process.pending) →
    o.batch ∈ t.received
  processes : ∀ id, t.processes id = none ∧ s.processes id = none ∨ ∃ p process, t.processes id = some p ∧ s.processes id = some process ∧
    Runs value layout (batchesOf s.chain) s.requests.parts p process

theorem Stores.read {layout : Layout V} {t : State V} {files : Protocol.Files} {map} (stores : Stores value layout t.files files) (read : t.IsRead map) :
    Stores value layout map.entries files where
  unique := fun a ha b hb => stores.unique a ((read.2 a).1 ha) b ((read.2 b).1 hb)
  file := fun f member => stores.file f ((read.2 f).1 member)
  write := fun w member => by obtain ⟨f, there, rest⟩ := stores.write w member; exact ⟨f, (read.2 f).2 there, rest⟩
  part := fun part member => by obtain ⟨f, there, rest⟩ := stores.part part member; exact ⟨f, (read.2 f).2 there, rest⟩

theorem simulates_start {layout : Layout V} : Simulates value layout ({} : State V) {} := by
  constructor <;> simp [batchesOf]
  constructor <;> simp

/-! ## What the invariant of the protocol says about the files and a process -/

theorem separate_ok {s : Protocol.State} {t : State V} {layout : Layout V} (inv : Protocol.Invariant code s) (reserved : Protocol.Reserved s)
    (sim : Simulates value layout t s) : Separate value layout s.files := by
  have sent : ∀ part ∈ s.files.parts, part ∈ s.requests.parts := fun part member => (inv.storedParts part (inv.files.2 part member)).1
  refine ⟨fun part member => (sim.layouts part (sent part member)).1, fun part member w held => inv.name (sent part member) (inv.files.1 w held),
    fun a ha b hb => inv.apart reserved (sent a ha) (sent b hb), fun w held => ?_⟩
  have := (Protocol.chain_after (files := []) (rest := s.chain) inv.chain).1
  rcases inv.stored w (inv.files.1 w held) with member | ⟨_, _, other, member, same⟩
  · exact Nat.lt_of_le_of_lt (Nat.zero_le _) (this w member)
  · rw [← same]; exact Nat.lt_of_le_of_lt (Nat.zero_le _) (this other member)

/-- What the lemmas on the functions assume about a process. -/
structure Bounds (process : Protocol.Process) : Prop where
  sorted : process.events.Sorted
  follows : Follows process.durable process.pending
  durable : process.durable ≤ process.position
  log : ∀ event ∈ process.log, 0 < event.2 ∧ event.2 ≤ process.durable
  pending : ∀ event ∈ (historyOf process.pending).log, process.durable < event.2 ∧ event.2 ≤ process.position

theorem bounds_ok {s : Protocol.State} (inv : Protocol.Invariant code s) {id : Nat} {process : Protocol.Process}
    (held : s.processes id = some process) : Bounds process := by
  obtain ⟨known, inv'⟩ := inv.processes id process held
  have last := Protocol.follows_bounds inv'.pending
  have := inv'.position
  refine ⟨?_, inv'.pending, by omega, fun event member => ?_, fun event member => ?_⟩
  · exact Protocol.sorted_sublist (inv'.keeps_events inv.valid).1 (inv'.sorted inv.valid inv.chain)
  · have old := (inv'.keeps inv.valid).1.subset member
    have := Protocol.known_bounds inv.chain inv'.isPrefix old
    obtain ⟨o, there, less, _⟩ := Protocol.mem_events old
    obtain ⟨rest, equal⟩ := inv'.isPrefix
    have := (Protocol.chain_after (files := []) (rest := s.chain) inv.chain).2.1 o (by rw [← equal, Protocol.batchesOf_append]; simp [there])
    rw [inv'.durable]; exact ⟨by omega, by assumption⟩
  · obtain ⟨o, there, less, less'⟩ := Protocol.mem_events member
    have := last.2 o there; omega

/-! ## Steps -/

theorem Represents.known_mono {known known' : List Ordered} {log : log_rs.Log V} {process : Protocol.Process} (rep : Represents value known log process)
    (more : ∀ o ∈ known, o ∈ known') : Represents value known' log process :=
  { rep with
    known := fun event member => by
      obtain ⟨o, held, rest⟩ := mem_tags.1 (rep.known event member)
      exact mem_tags.2 ⟨o, by simp only [List.mem_append] at held ⊢; exact held.imp_left (more o), rest⟩ }

theorem Runs.mono {layout layout' : Layout V} {known known' : List Ordered} {sent sent' : List (Compaction × Nat)} {p : Process V} {process : Protocol.Process}
    (runs : Runs value layout known sent p process) (more : ∀ o ∈ known, o ∈ known') (parts : ∀ part ∈ sent, part ∈ sent')
    (same : ∀ part ∈ sent, layout' part.1 = layout part.1) : Runs value layout' known' sent' p process :=
  { runs with
    log := runs.log.known_mono more
    parts := by
      rw [runs.parts]
      cases running : process.running with
      | none => rfl
      | some c =>
        have := runs.running c running
        exact congrArg some (same _ (this.1 0 this.2.1)).symm
    running := fun c h => ⟨fun index less => parts _ ((runs.running c h).1 index less), (runs.running c h).2⟩ }

/-- The step changes one process. -/
theorem processes_set {t t' : State V} {s s' : Protocol.State} {layout layout' : Layout V} (sim : Simulates value layout t s) {id : Nat} {p : Process V}
    {process : Protocol.Process} (runs : Runs value layout' (batchesOf s'.chain) s'.requests.parts p process)
    (left : ∀ other, t'.processes other = if other = id then some p else t.processes other)
    (right : ∀ other, s'.processes other = if other = id then some process else s.processes other)
    (more : ∀ o ∈ batchesOf s.chain, o ∈ batchesOf s'.chain) (parts : ∀ part ∈ s.requests.parts, part ∈ s'.requests.parts)
    (same : ∀ part ∈ s.requests.parts, layout' part.1 = layout part.1) :
    ∀ id, t'.processes id = none ∧ s'.processes id = none ∨ ∃ p process, t'.processes id = some p ∧ s'.processes id = some process ∧
      Runs value layout' (batchesOf s'.chain) s'.requests.parts p process := by
  intro other
  rw [left, right]
  split
  · exact .inr ⟨p, process, rfl, rfl, runs⟩
  · exact (sim.processes other).imp_right fun ⟨p, process, a, b, runs⟩ => ⟨p, process, a, b, runs.mono more parts same⟩

theorem Simulates.process {t : State V} {s : Protocol.State} {layout : Layout V} (sim : Simulates value layout t s) {id : Nat} {p : Process V}
    (held : t.processes id = some p) : ∃ process, s.processes id = some process ∧ Runs value layout (batchesOf s.chain) s.requests.parts p process := by
  rcases sim.processes id with ⟨none, _⟩ | ⟨p', process, a, b, runs⟩
  · rw [held] at none; cases none
  · rw [held] at a; cases a; exact ⟨process, b, runs⟩

/-- The step changes a process that sends nothing, and every batch of the process was received. -/
theorem Simulates.set' {t : State V} {s : Protocol.State} {layout : Layout V} (sim : Simulates value layout t s) {id : Nat} {p : Process V}
    {process : Protocol.Process} (runs : Runs value layout (batchesOf s.chain) s.requests.parts p process)
    (pending : ∀ o ∈ process.pending, o.batch ∈ t.received) : Simulates value layout (t.set id p) (s.set id process) :=
  { sim with
    received := fun o member => by
      rcases member with member | member | ⟨other, q, h, member⟩
      · exact sim.received o (.inl member)
      · exact sim.received o (.inr (.inl member))
      · simp only [Protocol.State.set] at h
        split at h
        · cases h; exact pending o member
        · exact sim.received o (.inr (.inr ⟨other, q, h, member⟩))
    processes := processes_set sim runs (fun _ => rfl) (fun _ => rfl) (fun _ h => h) (fun _ h => h) fun _ _ => rfl }

theorem Simulates.set {t : State V} {s : Protocol.State} {layout : Layout V} (sim : Simulates value layout t s) {id : Nat} {p : Process V}
    {process old : Protocol.Process} (held : s.processes id = some old) (runs : Runs value layout (batchesOf s.chain) s.requests.parts p process)
    (pending : ∀ o ∈ process.pending, o ∈ old.pending) : Simulates value layout (t.set id p) (s.set id process) :=
  sim.set' runs fun o member => sim.received o (.inr (.inr ⟨id, old, held, pending o member⟩))

/-- The step is none of the protocol. -/
theorem Simulates.stay {t : State V} {s : Protocol.State} {layout : Layout V} (sim : Simulates value layout t s) {id : Nat} {p : Process V}
    {process : Protocol.Process} (held : s.processes id = some process) (runs : Runs value layout (batchesOf s.chain) s.requests.parts p process) :
    Simulates value layout (t.set id p) s := by
  have := sim.set held runs fun _ h => h
  rwa [show s.set id process = s from ?_] at this
  simp only [Protocol.State.set]
  congr
  funext other
  split
  · rename_i same; rw [same, held]
  · rfl

/-! ## Files -/

theorem file_nonempty {s : Protocol.State} (inv : Protocol.Invariant code s) {w : File} (stored : w ∈ s.stored.writes) :
    ∀ o ∈ w.batches, o.batch.events ≠ [] := fun o member => by
  rcases inv.stored w stored with there | ⟨opening, _⟩
  · exact ((Protocol.chain_bounds inv.chain).2 o (List.mem_flatMap.2 ⟨w, there, member⟩)).2.2
  · rw [opening.2] at member; simp at member

theorem IsFile.isOpening {file : log_rs.File V} {w : File} (isFile : IsFile value file w) (nonempty : ∀ o ∈ w.batches, o.batch.events ≠ []) :
    w.isOpening ↔ file.first = file.last ∧ file.events.val = [] := by
  have : file.events.val = [] ↔ w.batches = [] := by
    rw [← tags_length_pos nonempty, ← isFile.events, List.length_map, List.length_eq_zero_iff]
  rw [this, Protocol.File.isOpening, ← isFile.first, ← isFile.last]
  exact and_congr_left fun _ => ⟨fun same => UScalar.eq_of_val_eq same, fun same => by rw [same]⟩

/-- The events of the files in the storage are durable. -/
theorem stored_known {t : State V} {s : Protocol.State} {layout : Layout V} (inv : Protocol.Invariant code s) (sim : Simulates value layout t s)
    {file} (there : file ∈ t.files) {event} (member : event ∈ file.2.events.val) : tag value event ∈ tags (batchesOf s.chain) := by
  rcases sim.stores.file file there with ⟨w, held, _, isFile⟩ | ⟨part, held, found⟩
  · have : tag value event ∈ tags w.batches := by rw [← isFile.events]; exact List.mem_map_of_mem member
    obtain ⟨o, there, rest⟩ := mem_tags.1 this
    rcases inv.stored w (inv.files.1 w held) with chained | ⟨opening, _⟩
    · exact mem_tags.2 ⟨o, List.mem_flatMap.2 ⟨w, chained, there⟩, rest⟩
    · rw [opening.2] at there; simp at there
  · exact (sim.layouts part (inv.storedParts part (inv.files.2 part held)).1).2 file (List.mem_of_getElem? found) event member

/-- The next name is that after the last file of the chain. -/
theorem next_name_eq {t : State V} {s : Protocol.State} {layout : Layout V} (inv : Protocol.Invariant code s) (reserved : Protocol.Reserved s)
    (sim : Simulates value layout t s) {map n} (read : t.IsRead map) (h : log_rs.next map = ok n) : n.val = lastOf s.chain + 1 := by
  have separate := separate_ok inv reserved sim
  have ⟨less, there⟩ := next_name_ok h
  have bounds := (Protocol.chain_bounds inv.chain).1
  have most : ∀ file ∈ t.files, file.2.last.val ≤ lastOf s.chain := fun file member => by
    rcases sim.stores.file file member with ⟨w, held, _, isFile⟩ | ⟨part, held, found⟩
    · rw [isFile.last]
      rcases inv.stored w (inv.files.1 w held) with chained | ⟨opening, less, _⟩
      · exact (bounds w chained).2
      · have := opening.1; omega
    · have isLayout := separate.isLayout part held
      have facts := isLayout.get found
      have := isLayout.count
      obtain ⟨f, member, _, last⟩ := (inv.parts part (inv.storedParts part (inv.files.2 part held)).1).1.reserved
      have := bounds f member
      rcases Nat.lt_or_ge (part.2 + 1) part.1.count with more | _
      · have := facts.2.2.2.2.1 more; omega
      · have := facts.2.2.2.2.2.1 (by omega); omega
  have upper : n.val ≤ lastOf s.chain + 1 := there.elim (by omega) fun ⟨file, member, same⟩ => by
    have := most file ((read.2 file).1 member); omega
  refine Nat.le_antisymm upper ?_
  cases last : s.chain.getLast? with
  | none => simp only [lastOf, last, Option.map_none, Option.getD_none]; rcases there with one | ⟨file, _, same⟩ <;> omega
  | some f =>
    have member := List.mem_of_getLast? last
    have same : lastOf s.chain = f.last := by simp [lastOf, last]
    suffices ∃ file ∈ t.files, file.2.last.val = f.last by
      obtain ⟨file, member, same'⟩ := this
      have := less file ((read.2 file).2 member); omega
    rcases inv.present f member with stored | ⟨_, c, complete, earlier⟩
    · obtain ⟨file, member, _, isFile⟩ := sim.stores.write f stored
      exact ⟨file, member, isFile.last⟩
    · have ⟨positive, all⟩ := complete.resolve_left fun h => by subst h; simp at earlier
      have isLayout := separate.isLayout _ (all 0 positive)
      have := isLayout.count
      obtain ⟨g, held, first, last⟩ := (inv.parts _ (inv.storedParts _ (inv.files.2 _ (all 0 positive))).1).1.reserved
      have := bounds g held
      have := bounds f member
      simp only at *
      cases Protocol.chain_unique inv.chain member held (by omega) (by omega)
      obtain ⟨file, there, found⟩ := sim.stores.part _ (all (c.count - 1) (by omega))
      exact ⟨file, there, ((isLayout.get found).2.2.2.2.2.1 (by simp only; omega)).trans last.symm⟩

/-- The name of the write of a process is not in the range of a compaction. -/
theorem write_name {s : Protocol.State} (inv : Protocol.Invariant code s) {id : Nat} {process : Protocol.Process} (held : s.processes id = some process) {part : Compaction × Nat} (sent : part ∈ s.requests.parts) :
    ¬ (part.1.start ≤ process.durable + 1 ∧ process.durable + 1 ≤ part.1.last) := by
  rintro ⟨left, right⟩
  obtain ⟨known, inv'⟩ := inv.processes id process held
  obtain ⟨g, there, first, last⟩ := (inv.parts part sent).1.reserved
  have bounds := (Protocol.chain_bounds inv.chain).1
  have := bounds g there
  rcases inv'.free inv.chain with ⟨f, member, same⟩ | whole
  · have := bounds f member
    cases Protocol.chain_unique inv.chain there member (by omega) (by omega); omega
  · have durable := inv'.durable
    rw [← whole] at durable; omega

variable (value code) in
/-- The state of the code follows from that of the protocol after one step, or none. -/
def Follow (t' : State V) (s : Protocol.State) : Prop :=
  ∃ s' layout, (s' = s ∨ Protocol.Step code s s') ∧ Simulates value layout t' s'

section
variable {t : State V} {s : Protocol.State} {layout : Layout V} (inv : Protocol.Invariant code s) (reserved : Protocol.Reserved s)
  (sim : Simulates value layout t s)
include sim

theorem create_step {id : Nat} {file : log_rs.File V} (sent : (id, file) ∈ t.requests) (free : ∀ other ∈ t.files, other.1 ≠ file.first) :
    Follow value code { t with files := (file.first, file) :: t.files, created := (id, file) :: t.created } s := by
  obtain ⟨w, held, sender, isFile⟩ := sim.requests _ sent
  have untaken : ∀ other ∈ s.files.writes, other.first ≠ w.first := fun other member same => by
    obtain ⟨f, there, named, isFile'⟩ := sim.stores.write other member
    exact free f there (UScalar.eq_of_val_eq (by rw [named, isFile'.first, same, isFile.first]))
  refine ⟨_, layout, .inr (.create w held untaken), ?_⟩
  have more : ∀ o ∈ batchesOf s.chain, o ∈ batchesOf (if w.first = lastOf s.chain + 1 then s.chain ++ [w] else s.chain) := fun o member => by
    split
    · rw [Protocol.batchesOf_append]; exact List.mem_append_left _ member
    · exact member
  exact { sim with
    stores := {
      unique := fun a ha b hb same => by
        rcases List.mem_cons.1 ha with rfl | ha <;> rcases List.mem_cons.1 hb with rfl | hb
        · rfl
        · exact absurd same.symm (free b hb)
        · exact absurd same (free a ha)
        · exact sim.stores.unique a ha b hb same
      file := fun f member => by
        rcases List.mem_cons.1 member with rfl | member
        · exact .inl ⟨w, by simp, rfl, isFile⟩
        · exact (sim.stores.file f member).imp_left fun ⟨w', held, rest⟩ => ⟨w', List.mem_append_left _ held, rest⟩
      write := fun w' member => by
        rcases List.mem_append.1 member with member | member
        · obtain ⟨f, there, rest⟩ := sim.stores.write w' member; exact ⟨f, List.mem_cons_of_mem _ there, rest⟩
        · cases List.mem_singleton.1 member; exact ⟨_, List.mem_cons_self .., rfl, isFile⟩
      part := fun part member => by
        obtain ⟨f, there, found⟩ := sim.stores.part part member; exact ⟨f, List.mem_cons_of_mem _ there, found⟩ }
    layouts := fun part member => ⟨(sim.layouts part member).1, fun f there event inside => by
      obtain ⟨o, held, rest⟩ := mem_tags.1 ((sim.layouts part member).2 f there event inside)
      exact mem_tags.2 ⟨o, more o held, rest⟩⟩
    created := fun request member => by
      rcases List.mem_cons.1 member with rfl | member
      · exact ⟨w, by simp, sender, isFile⟩
      · obtain ⟨w', held, rest⟩ := sim.created request member; exact ⟨w', List.mem_cons_of_mem _ held, rest⟩
    received := fun o member => by
      rcases member with member | member
      · dsimp only at member
        split at member
        · rw [Protocol.batchesOf_append, List.mem_append] at member
          rcases member with member | member
          · exact sim.received o (.inl member)
          · exact sim.received o (.inr (.inl ⟨w, held, by simpa [batchesOf] using member⟩))
        · exact sim.received o (.inl member)
      · exact sim.received o (.inr member)
    processes := fun other => (sim.processes other).imp_right fun ⟨p, process, a, b, runs⟩ =>
      ⟨p, process, a, b, runs.mono more (fun _ h => h) fun _ _ => rfl⟩ }

include inv

include reserved in
theorem put_step {file : key_rs.Position × log_rs.File V} (sent : file ∈ t.parts) :
    Follow value code { t with files := file :: t.files.filter (·.1 ≠ file.1), stored := file :: t.stored } s := by
  obtain ⟨part, held, found⟩ := sim.parts _ sent
  refine ⟨_, layout, .inr (.put part held), ?_⟩
  have isLayout := (sim.layouts part held).1
  have facts := isLayout.get found
  have count := isLayout.count
  exact { sim with
    stores := {
      unique := fun a ha b hb same => by
        rcases List.mem_cons.1 ha with rfl | ha <;> rcases List.mem_cons.1 hb with rfl | hb
        · rfl
        · have := (List.mem_filter.1 hb).2; simp [same] at this
        · have := (List.mem_filter.1 ha).2; simp [same] at this
        · exact sim.stores.unique a (List.mem_filter.1 ha).1 b (List.mem_filter.1 hb).1 same
      file := fun f member => by
        rcases List.mem_cons.1 member with rfl | member
        · exact .inr ⟨part, by simp, found⟩
        · exact (sim.stores.file f (List.mem_filter.1 member).1).imp_right fun ⟨part', held, rest⟩ => ⟨part', List.mem_cons_of_mem _ held, rest⟩
      write := fun w member => by
        obtain ⟨f, there, named, isFile⟩ := sim.stores.write w member
        refine ⟨f, List.mem_cons_of_mem _ (List.mem_filter.2 ⟨there, ?_⟩), named, isFile⟩
        have := inv.name held (inv.files.1 w member)
        simp only [decide_eq_true_eq]
        intro same
        rw [← isFile.first, ← named, same] at this
        exact this ⟨by omega, by omega⟩
      part := fun other member => by
        rcases List.mem_cons.1 member with rfl | member
        · exact ⟨file, by simp, found⟩
        · obtain ⟨f, there, found'⟩ := sim.stores.part other member
          by_cases same : f.1 = file.1
          · have sent' := (inv.storedParts other (inv.files.2 other member)).1
            have facts' := (sim.layouts other sent').1.get found'
            have := (sim.layouts other sent').1.count
            have equal := inv.apart reserved sent' held (by rw [same] at facts'; omega) (by rw [same] at facts'; omega)
            refine ⟨file, by simp, ?_⟩
            rw [equal] at facts' ⊢
            rw [show other.2 = part.2 by rw [same] at facts'; omega]; exact found
          · exact ⟨f, List.mem_cons_of_mem _ (List.mem_filter.2 ⟨there, by simpa using same⟩), found'⟩ }
    stored := fun f member => by
      rcases List.mem_cons.1 member with rfl | member
      · exact ⟨part, by simp, found⟩
      · obtain ⟨part', held, rest⟩ := sim.stored f member; exact ⟨part', List.mem_cons_of_mem _ held, rest⟩ }

theorem delete_step {n : key_rs.Position} (sent : n ∈ t.deletions) : Follow value code { t with files := t.files.filter (·.1 ≠ n) } s := by
  refine ⟨_, layout, .inr (.delete n.val (sim.deletions n sent)), ?_⟩
  have named : ∀ part ∈ s.files.parts, ∀ f, (layout part.1)[part.2]? = some f → f.1.val = part.1.start + part.2 := fun part member f found =>
    ((sim.layouts part (inv.storedParts part (inv.files.2 part member)).1).1.get found).2.1
  exact { sim with
    stores := {
      unique := fun a ha b hb => sim.stores.unique a (List.mem_filter.1 ha).1 b (List.mem_filter.1 hb).1
      file := fun f member => by
        obtain ⟨member, other⟩ := List.mem_filter.1 member
        have other : f.1 ≠ n := by simpa using other
        have other : f.1.val ≠ n.val := fun same => other (UScalar.eq_of_val_eq same)
        rcases sim.stores.file f member with ⟨w, held, same, isFile⟩ | ⟨part, held, found⟩
        · exact .inl ⟨w, List.mem_filter.2 ⟨held, by simpa [← isFile.first, ← same] using other⟩, same, isFile⟩
        · exact .inr ⟨part, List.mem_filter.2 ⟨held, by simpa [← named part held f found] using other⟩, found⟩
      write := fun w member => by
        obtain ⟨member, other⟩ := List.mem_filter.1 member
        obtain ⟨f, there, same, isFile⟩ := sim.stores.write w member
        refine ⟨f, List.mem_filter.2 ⟨there, ?_⟩, same, isFile⟩
        simp only [decide_eq_true_eq] at other ⊢
        rintro rfl; exact other (by rw [← isFile.first, ← same])
      part := fun part member => by
        obtain ⟨member, other⟩ := List.mem_filter.1 member
        obtain ⟨f, there, found⟩ := sim.stores.part part member
        refine ⟨f, List.mem_filter.2 ⟨there, ?_⟩, found⟩
        simp only [decide_eq_true_eq] at other ⊢
        intro same; exact other (by rw [← same]; exact (named part member f found).symm) } }

theorem poll_step (clones : Clones clone) {id : Nat} {p : Process V} {now action log} (held : t.processes id = some p) (idle : p.action = none)
    (h : log_rs.Log.poll clone p.log now = ok (action, log)) : Follow value code { t.set id { p with
        log, action := match action with | .Wait _ => none | _ => some action } with
      requests := match action with | .Create _ file => (id, file) :: t.requests | _ => t.requests } s := by
  obtain ⟨process, held', runs⟩ := sim.process held
  have bounds := bounds_ok inv held'
  have idle' := runs.action
  rw [idle] at idle'
  have polled := poll_ok clones id runs.log bounds.sorted bounds.follows idle' h
  -- The state of the protocol remains.
  have stay : Represents value (batchesOf s.chain) log process → ∀ action', IsAction value log.is_replaced process.write action' → Follow value code { t.set id { p with log, action := action' } with requests := t.requests } s :=
    fun rep action' action => ⟨s, layout, .inl rfl, sim.stay held' { runs with log := rep, action }⟩
  cases action with
  | Wait now => exact stay polled.1 none (polled.2 ▸ idle')
  | Look n => exact stay polled.1 (some (.Look n)) polled.2
  | Close => exact stay polled.1 (some .Close) (polled.2 ▸ idle')
  | Create n file =>
    obtain ⟨process', w, named, isFile, writes, rep⟩ := polled
    have idle' : process.write = none := by
      refine idle'.resolve_left fun replaced => ?_
      simp only [log_rs.Log.poll, replaced, ite_eq_left, ok.injEq, Prod.mk.injEq] at h
      cases h.1
    obtain ⟨step, write, pending, running, pages, replies, taken, sent⟩ : Protocol.Step code s { s.set id process' with
          requests := { s.requests with writes := w :: s.requests.writes } } ∧
        process'.write = some w ∧ process'.pending = process.pending ∧ process'.running = process.running ∧ process'.pages = process.pages ∧
        process'.replies = process.replies ∧ (process.running ≠ none → process'.reserved = process.reserved) ∧ ∀ o ∈ w.batches, o ∈ process.pending := by
      rcases writes with ⟨count, some', batches, file', rfl⟩ | ⟨start, last, free, after, taken, less, file', rfl⟩
      · exact ⟨.write id process count w held' idle' some' batches file', rfl, rfl, rfl, rfl, rfl, fun _ => rfl,
          fun o member => by rw [file'] at member; exact List.mem_of_mem_take member⟩
      · refine ⟨.reserve id process start last w held' idle' free after taken less file', rfl, rfl, rfl, rfl, rfl, fun running => ?_,
          fun o member => by rw [file'] at member; exact List.mem_of_mem_take member⟩
        obtain ⟨c, running⟩ := Option.ne_none_iff_exists'.1 running
        obtain ⟨_, _, start, reserved, _⟩ := runs.running c running
        rw [free] at reserved; cases reserved
    refine ⟨_, layout, .inr step, ?_⟩
    have runs' : Runs value layout (batchesOf s.chain) s.requests.parts { p with log, action := some (.Create n file) } process' :=
      { log := rep
        action := ⟨w, write, isFile, named⟩
        parts := by rw [running]; exact runs.parts
        running := fun c h => by
          rw [running] at h
          have := runs.running c h
          rwa [taken (by rw [h]; simp)]
        pages := pages ▸ runs.pages
        replies := replies ▸ runs.replies }
    have sim' := sim.set held' runs' fun _ member => pending ▸ member
    exact { sim' with
      requests := fun request member => by
        rcases List.mem_cons.1 member with rfl | member
        · refine ⟨w, by simp, ?_, isFile⟩
          rcases writes with ⟨_, _, _, rfl, _⟩ | ⟨_, _, _, _, _, _, rfl, _⟩ <;> rfl
        · obtain ⟨w', held, rest⟩ := sim.requests request member; exact ⟨w', List.mem_cons_of_mem _ held, rest⟩
      received := fun o member => by
        rcases member with member | ⟨w', member, inside⟩ | member
        · exact sim'.received o (.inl member)
        · rcases List.mem_cons.1 member with rfl | member
          · exact sim.received o (.inr (.inr ⟨id, process, held', sent o inside⟩))
          · exact sim'.received o (.inr (.inl ⟨w', member, inside⟩))
        · exact sim'.received o (.inr (.inr member)) }

/-- The storage has the file of the write. `other` is what the storage reports. -/
theorem stored_step {id : Nat} {p : Process V} {process : Protocol.Process} {w other : File} {log}
    (held' : s.processes id = some process) (runs : Runs value layout (batchesOf s.chain) s.requests.parts p process)
    (write : process.write = some w) (stored : other ∈ s.stored.writes) (same : other.first = w.first) (opening : ¬ other.isOpening)
    (step : w ∈ s.stored.writes → Protocol.Step code s (s.set id (process.created w)))
    (h : log_rs.Log.created clone p.log = ok log) : Follow value code (t.set id { p with log, action := none }) s := by
  obtain ⟨known, inv'⟩ := inv.processes id process held'
  obtain ⟨sent, _, continues, opening', _, rest, pending, follows⟩ := inv'.write w write
  have chained := (inv.stored other stored).resolve_right fun h => opening h.1
  cases inv.same w sent other chained same opening' opening
  have bounds := Protocol.continues_bounds continues
  have ⟨rep, _⟩ := created_ok runs.log write continues.1 (by omega) pending (fun o member => (bounds.2.2 o member).2.2) follows
    (fun o member => List.mem_flatMap.2 ⟨w, chained, member⟩) h
  exact ⟨_, layout, .inr (step stored), sim.set held' { runs with log := rep, action := .inr rfl } fun _ member => List.mem_of_mem_drop member⟩

theorem created_step {id : Nat} {p : Process V} {n file log} (held : t.processes id = some p) (action : p.action = some (.Create n file))
    (answer : (id, file) ∈ t.created) (h : log_rs.Log.created clone p.log = ok log) : Follow value code (t.set id { p with log, action := none }) s := by
  obtain ⟨process, held', runs⟩ := sim.process held
  have write := runs.action
  rw [action] at write
  obtain ⟨w, write, isFile, _⟩ := write
  obtain ⟨other, stored, _, isFile'⟩ := sim.created _ answer
  obtain ⟨known, inv'⟩ := inv.processes id process held'
  have file' := inv'.write w write
  refine stored_step inv sim held' runs write stored (by rw [← isFile'.first, ← isFile.first]) (fun opening => file'.2.2.2.1 ?_)
    (fun stored => .created id process w held' write stored) h
  exact (isFile.isOpening (Protocol.follows_nonempty file'.2.2.1.2.2.1)).2 ((isFile'.isOpening (file_nonempty inv stored)).1 opening)

theorem exists_step {id : Nat} {p : Process V} {n file log} (held : t.processes id = some p)
    (action : (∃ file, p.action = some (.Create n file)) ∨ p.action = some (.Look n)) (there : (n, file) ∈ t.files)
    (h : log_rs.Log.exists clone p.log file = ok log) : Follow value code (t.set id { p with log, action := none }) s := by
  obtain ⟨process, held', runs⟩ := sim.process held
  rcases exists_ok h with rfl | ⟨writes, opening, created⟩
  · exact ⟨s, layout, .inl rfl, sim.stay held' { runs with log := { runs.log with }, action := .inl rfl }⟩
  · have write := runs.action
    rcases action with ⟨file', action⟩ | action
    · rw [action] at write
      obtain ⟨w, write, isFile, named⟩ := write
      obtain ⟨known, inv'⟩ := inv.processes id process held'
      have file' := inv'.write w write
      rcases sim.stores.file _ there with ⟨other, stored, named', isFile'⟩ | ⟨part, held, found⟩
      · simp only at named' isFile'
        have same : other.first = w.first := by rw [← isFile'.first, ← named', named, isFile.first]
        have stored' := inv.files.1 other stored
        have opening := mt (isFile'.isOpening (file_nonempty inv stored')).1 opening
        exact stored_step inv sim held' runs write stored' same opening (fun _ => .exists id process w other held' write stored same opening) created
      · have sent := (inv.storedParts part (inv.files.2 part held)).1
        have isLayout := (sim.layouts part sent).1
        have facts := isLayout.get found
        have := isLayout.count
        have first : n.val = process.durable + 1 := by rw [named, isFile.first]; exact file'.2.2.1.1
        simp only at facts
        exact absurd ⟨by omega, by omega⟩ (write_name inv held' sent)
    · rw [action] at write
      have := runs.log.write
      rw [write] at this
      cases written : p.log.write with
      | none => exact absurd written writes
      | some _ => rw [written] at this; cases this

theorem opened_step {id : Nat} {map} {n n' : key_rs.Position} {file : log_rs.File V} {blobs log} (free : t.processes id = none)
    (reserved : Protocol.Reserved s)
    (opening : log_rs.File.opening V n = ok file) (answer : (id, file) ∈ t.created) (read : t.IsRead map) (next : key_rs.Position.next n = ok n')
    (next' : log_rs.next map = ok n') (h : log_rs.Log.open map blobs = ok (.Ok log)) : Follow value code (t.set id { log }) s := by
  have free' : s.processes id = none := by
    rcases sim.processes id with ⟨_, none⟩ | ⟨p, _, some', _⟩
    · exact none
    · rw [free] at some'; cases some'
  have separate := separate_ok inv reserved sim
  have next := next_position_ok next
  have last := next_name_eq inv reserved sim read next'
  simp only [log_rs.File.opening, ok.injEq] at opening
  subst opening
  obtain ⟨w, stored, sender, isFile⟩ := sim.created _ answer
  -- The file of the opening is the last one of the chain.
  have opened : w.isOpening := (isFile.isOpening (file_nonempty inv stored)).2 ⟨rfl, rfl⟩
  have first : w.first = n.val := isFile.first.symm
  have equal : w = ⟨n.val, n.val, [], id⟩ := by
    have : w.last = n.val := isFile.last.symm
    cases w; simp only at first this sender; have := opened.2; simp only at this; simp_all
  have bounds := Protocol.chain_bounds inv.chain
  have member : w ∈ s.chain := (inv.stored w stored).resolve_right fun h => by have := h.2.1; omega
  have stores := sim.stores.read read
  obtain ⟨c, complete, most, facts⟩ := open_ok stores separate rfl read.1 h
  obtain ⟨before, writes, chain, last', _, isRead⟩ := inv.split complete most
  obtain ⟨events, inFiles, index, position, durable, compacted, names, write, compaction, replaced, pending⟩ := (facts writes isRead).1 log rfl
  have ends : lastOf s.chain = n.val := by omega
  have some' : writes ≠ [] := fun none => by
    rw [none, List.append_nil] at chain
    have less := bounds.1 w member
    rcases inv.complete complete with rfl | inv'
    · have := (Protocol.chain_after (files := []) (rest := s.chain) inv.chain).1 w member
      rw [← chain] at last'; simp only at last'; omega
    · obtain ⟨f, there, early, late⟩ := inv'.reserved
      have := bounds.1 f there
      rw [← chain] at last'
      have := inv'.count
      cases Protocol.chain_unique inv.chain member there (by omega) (by omega); omega
  have position : log.position.val = n.val := by
    rw [position some', ← ends, chain]
    simp only [lastOf, List.getLast?_append_of_ne_nil _ some']
  have step := Protocol.Step.opened (code := code) id n.val c writes free' (equal ▸ stored) (by rw [inv.next]; omega) isRead
  refine ⟨_, layout, .inr step, ?_⟩
  have less : ∀ event ∈ log.events.val, event.position.val ≤ n.val := fun event inside => by
    obtain ⟨f, there, inside⟩ := inFiles event inside
    obtain ⟨o, held, there, _⟩ := mem_tags.1 (stored_known inv sim ((read.2 f).1 there) inside)
    have := (Protocol.mem_ordered there).2
    have := (bounds.2 o held).2.1
    simp only [tag, view] at *; omega
  refine sim.set' ?_ (by simp)
  constructor
  · constructor
    · rw [events]; simp [Protocol.Process.events, historyOf, History.log]
    · rw [List.filter_eq_nil_iff.2 fun event inside => by have := less event inside; simp; omega]; rfl
    · intro event inside
      obtain ⟨f, there, inside⟩ := inFiles event inside
      rw [tags_append]; exact List.mem_append_left _ (stored_known inv sim ((read.2 f).1 there) inside)
    · rw [events] at index; simpa [Protocol.Process.events, historyOf, History.log] using index
    · exact position
    · simp [after, endOf]
    · rw [durable]; exact position
    · exact compacted
    · intro m inside
      obtain ⟨f, there, rfl, other⟩ := names m inside
      refine List.mem_append.2 ?_
      rcases stores.file f there with ⟨w', held, same, isFile'⟩ | ⟨part, held, found⟩
      · refine .inl (List.mem_map.2 ⟨w', List.mem_filter.2 ⟨held, ?_⟩, by rw [same]; exact isFile'.first.symm⟩)
        exact Protocol.isOpening_iff.2 (mt (isFile'.isOpening (file_nonempty inv (inv.files.1 w' held))).1 other)
      · refine .inr (List.mem_map.2 ⟨part, held, ?_⟩)
        exact ((separate.isLayout part held).get found).2.1.symm
    · rw [write]; rfl
    · rw [compaction]; rfl
    · rw [List.filter_eq_nil_iff.2 fun event inside => by have := less event inside; simp; omega, pending]; rfl
    · rw [write]; exact nofun
  · exact .inr rfl
  · rfl
  · simp
  · rfl
  · simp

omit sim in
include reserved in
/-- A compaction is not run twice. -/
theorem compact_fresh {id : Nat} {process : Protocol.Process} (held : s.processes id = some process) (idle : process.running = none) {c : Compaction} {start : Nat}
    (range : process.reserved = some (start, c.last)) (durable : c.last ≤ process.durable) (index : Nat) : (c, index) ∉ s.requests.parts := fun sent => by
  obtain ⟨file, there, sender, last⟩ := reserved.owner id process start c.last held range
  obtain ⟨known, inv'⟩ := inv.processes id process held
  have there : file ∈ s.chain := there.resolve_right fun write => by
    have := (inv'.write file write).2.2.1
    have := this.1; have := (inv'.write file write).2.2.1.2.1; omega
  have := reserved.running _ sent file there last process start (sender ▸ held) range
  rw [idle] at this; cases this

theorem compact_step (clones : Clones clone) (gap : Protocol.Gap s) {id : Nat} {p : Process V} {files log} (held : t.processes id = some p) (idle : p.parts = none)
    (reserved : Protocol.Reserved s) (h : log_rs.Log.compact clone p.log = ok (some files, log)) :
    Follow value code { t.set id { p with log, parts := some files.val } with parts := files.val ++ t.parts } s := by
  obtain ⟨process, held', runs⟩ := sim.process held
  have idle' : process.running = none := by
    have := runs.parts; rw [idle] at this
    cases running : process.running with
    | none => rfl
    | some c => rw [running] at this; cases this
  have bounds := bounds_ok inv held'
  have positive : ∀ event ∈ process.events, 0 < event.2 := fun event member => by
    rcases List.mem_append.1 member with member | member
    · exact (bounds.log event member).1
    · have := (bounds.pending event member).1; omega
  obtain ⟨c, start, range, starts, durable, count, room, keeps, names, isCompaction, from', rep, replaced, _⟩ := compact_ok clones runs.log bounds.sorted positive
    (fun event member => (bounds.pending event member).1) (gap id process · · held') h
  have fresh := compact_fresh inv reserved held' idle' range durable
  let layout' : Layout V := fun other => if other = c then files.val else layout other
  have same : ∀ part ∈ s.requests.parts, layout' part.1 = layout part.1 := fun part member => by
    simp only [layout']
    split
    · rename_i equal; exact absurd (equal ▸ member) (fresh part.2)
    · rfl
  have new : layout' c = files.val := by simp [layout']
  have isLayout : IsLayout value c files.val := by
    refine ⟨names, isCompaction, ?_, count, room⟩
    obtain ⟨known, inv'⟩ := inv.processes id process held'
    obtain ⟨_, _, f, there, first, _⟩ := inv'.reserved _ _ range
    have : 0 < f.first := by
      rcases there with there | write
      · obtain ⟨rest, equal⟩ := inv'.isPrefix
        have := (Protocol.chain_after (files := []) (rest := s.chain) inv.chain).1 f (by rw [← equal]; exact List.mem_append_left _ there)
        omega
      · have := (inv'.write f write).2.2.1.1; omega
    omega
  have parts : ∀ part ∈ s.requests.parts, part ∈ (List.range c.count).map (c, ·) ++ s.requests.parts := fun _ h => List.mem_append_right _ h
  have all : ∀ index < c.count, (c, index) ∈ (List.range c.count).map (c, ·) ++ s.requests.parts := fun index less =>
    List.mem_append_left _ (List.mem_map.2 ⟨index, List.mem_range.2 less, rfl⟩)
  -- Of the parts that were sent before, the files are the same.
  have old : ∀ {part : Compaction × Nat} {f}, part ∈ s.requests.parts → (layout part.1)[part.2]? = some f → (layout' part.1)[part.2]? = some f :=
    fun member found => by rw [same _ member]; exact found
  have sentOf : ∀ part ∈ s.files.parts, part ∈ s.requests.parts := fun part member => (inv.storedParts part (inv.files.2 part member)).1
  refine ⟨_, layout', .inr (.compact id process c held' idle' ⟨start, range, by omega⟩ durable count room keeps), ?_⟩
  exact { sim with
    stores := { sim.stores with
      file := fun f member => (sim.stores.file f member).imp_right fun ⟨part, held, found⟩ => ⟨part, held, old (sentOf part held) found⟩
      part := fun part member => by
        obtain ⟨f, there, found⟩ := sim.stores.part part member; exact ⟨f, there, old (sentOf part member) found⟩ }
    layouts := fun part member => by
      rcases List.mem_append.1 member with member | member
      · obtain ⟨index, _, rfl⟩ := List.mem_map.1 member
        simp only [new]
        refine ⟨isLayout, fun f there event inside => ?_⟩
        have : view value event ∈ c.log := by
          rw [← isCompaction.events]
          exact List.mem_map_of_mem (List.mem_flatMap.2 ⟨f.2, List.mem_map_of_mem there, inside⟩)
        have less : event.position.val ≤ c.last := of_decide_eq_true (List.mem_filter.1 (keeps.1.subset this)).2
        obtain ⟨o, held, there', rest⟩ := mem_tags.1 (runs.log.known event (from' f there event inside))
        refine mem_tags.2 ⟨o, (List.mem_append.1 held).resolve_right fun pending => ?_, there', rest⟩
        have := ((Protocol.follows_bounds bounds.follows).2 o pending).1
        have : o.position ≤ event.position.val := (Protocol.mem_ordered there').1
        omega
      · rw [same part member]; exact sim.layouts part member
    parts := fun f member => by
      rcases List.mem_append.1 member with member | member
      · obtain ⟨index, found⟩ := List.mem_iff_getElem?.1 member
        exact ⟨(c, index), all index (isLayout.get found).1, by simpa only [new] using found⟩
      · obtain ⟨part, held, found⟩ := sim.parts f member
        exact ⟨part, parts part held, old held found⟩
    stored := fun f member => by
      obtain ⟨part, held, found⟩ := sim.stored f member
      exact ⟨part, held, old (inv.storedParts part held).1 found⟩
    received := fun o member => by
      rcases member with member | member | ⟨other, q, h, member⟩
      · exact sim.received o (.inl member)
      · exact sim.received o (.inr (.inl member))
      · simp only [Protocol.State.set] at h
        split at h
        · cases h; exact sim.received o (.inr (.inr ⟨id, process, held', member⟩))
        · exact sim.received o (.inr (.inr ⟨other, q, h, member⟩))
    processes := processes_set (id := id) sim (p := { p with log, parts := some files.val }) (process := process.compact c)
      { log := rep
        action := by dsimp only; rw [replaced]; exact runs.action
        parts := by simp [Protocol.Process.compact, new]
        running := fun c' same => by cases same; exact ⟨all, count, start, range, starts⟩
        pages := runs.pages
        replies := runs.replies } (fun _ => rfl) (fun _ => rfl) (fun _ h => h) parts same }

include reserved in
theorem compacted_step {id : Nat} {p : Process V} {files now names blobs log} (held : t.processes id = some p) (parts : p.parts = some files)
    (stored : ∀ file ∈ files, file ∈ t.stored) (h : log_rs.Log.impl.compacted clone p.log now = ok ((names, blobs), log)) :
    Follow value code { t.set id { p with log, parts := none } with deletions := names.elements ++ t.deletions } s := by
  obtain ⟨process, held', runs⟩ := sim.process held
  have equal := runs.parts
  rw [parts] at equal
  obtain ⟨c, running, equal⟩ := Option.map_eq_some_iff.1 equal.symm
  subst equal
  obtain ⟨sent, positive, start, range, starts⟩ := runs.running c running
  have ⟨gone, replaced, rep⟩ := compacted_ok runs.log range starts h
  have isLayout : IsLayout value c (layout c) := (sim.layouts _ (sent 0 positive)).1
  have length := isLayout.length
  have count := isLayout.count
  have all : ∀ index < c.count, (c, index) ∈ s.stored.parts := fun index less => by
    have found := List.getElem?_eq_getElem (show index < (layout c).length by omega)
    obtain ⟨part, held, found'⟩ := sim.stored _ (stored _ (List.getElem_mem (show index < (layout c).length by omega)))
    have sent' := (inv.storedParts part held).1
    have facts := isLayout.get found
    have facts' := (sim.layouts part sent').1.get found'
    have := (sim.layouts part sent').1.count
    have same : part.1 = c := inv.apart reserved sent' (sent 0 positive) (by simp only; omega) (by simp only; omega)
    obtain ⟨c', index'⟩ := part
    simp only at same facts'
    subst same
    rwa [show index = index' by omega]
  refine ⟨_, layout, .inr (.compacted id process c held' running all), ?_⟩
  have sim' := sim.set (p := { p with log, parts := none }) (process := { process with
      reserved := none, running := none, names := process.names.filter (c.start ≤ ·) }) held'
    { log := rep
      action := by dsimp only; rw [replaced]; exact runs.action
      parts := rfl
      running := nofun
      pages := runs.pages
      replies := runs.replies } fun _ member => member
  exact { sim' with
    deletions := fun n member => by
      rcases List.mem_append.1 member with member | member
      · exact List.mem_append_left _ (gone n member)
      · exact List.mem_append_right _ (sim.deletions n member) }

theorem append_step {id : Nat} {p : Process V} {batch : log_rs.Batch V} {batch' : Protocol.Batch} {time now result log} (held : t.processes id = some p)
    (isBatch : IsBatch value batch batch')
    (from' : batch' ∈ t.batches ∨ batch'.FromApp code (· ∈ p.pages))
    (ids : ∀ other ∈ t.received, other.id = batch'.id → other = batch') (h : log_rs.Log.append clone p.log batch time now = ok (result, log)) :
    Follow value code { t.set id { p with log, replies := match result with
        | .Ok position => (batch', position) :: p.replies
        | .Err _ => p.replies } with received := batch' :: t.received } s := by
  obtain ⟨process, held', runs⟩ := sim.process held
  have bounds := bounds_ok inv held'
  -- More batches were received.
  have sim₁ : Simulates value layout { t with received := batch' :: t.received } s :=
    { sim with received := fun o member => List.mem_cons_of_mem _ (sim.received o member) }
  obtain ⟨known, inv'⟩ := inv.processes id process held'
  rcases append_ok runs.log bounds.sorted (fun file write => by
      obtain ⟨_, _, _, _, _, rest, pending, _⟩ := inv'.write file write
      rw [pending]; simp) bounds.durable (fun file write => (inv'.write file write).2.2.2.2.1) bounds.follows isBatch (fun o member => ids o.batch (sim.received o (by
      rcases List.mem_append.1 member with member | member
      · exact .inl member
      · exact .inr (.inr ⟨id, process, held', member⟩)))) h with
    ⟨r, rfl, rfl⟩ | ⟨position, o, rfl, rfl, same, event, inside, place, there⟩ | ⟨rfl, accepts, rep, replaced⟩
  · exact ⟨s, layout, .inl rfl, sim₁.stay held' runs⟩
  · have step : Protocol.Step code s (s.set id { process with replies := o :: process.replies }) :=
      .repeat id process o held' (there.imp_right fun ⟨held, logged⟩ => ⟨held, event, inside, logged⟩)
    refine ⟨_, layout, .inr step, sim₁.set held' { runs with
      log := { runs.log with }
      replies := fun reply member => ?_ } fun _ member => member⟩
    rcases List.mem_cons.1 member with rfl | member
    · refine ⟨o, by simp, same, ?_⟩
      have : o.batch.events ≠ [] := fun empty => by simp [historyOf, Ordered.entry, History.log, empty] at inside
      rw [ite_eq_right this, ← place]; exact (Protocol.mem_ordered inside).1
    · obtain ⟨o', held, rest⟩ := runs.replies reply member; exact ⟨o', List.mem_cons_of_mem _ held, rest⟩
  · refine ⟨_, layout, .inr (.append id process batch' held' (by rw [Protocol.State.has, ← sim.batches, ← runs.pages]; exact from') accepts), ?_⟩
    refine sim₁.set' { log := rep, action := by dsimp only; rw [replaced]; exact runs.action, parts := runs.parts, running := runs.running, pages := runs.pages, replies := fun reply member => ?_ } fun o member => ?_
    · rcases List.mem_cons.1 member with rfl | member
      · refine ⟨_, List.mem_cons_self .., rfl, ?_⟩
        have := rep.position
        simp only [Protocol.Process.append] at this
        dsimp only
        rw [this]
        split
        · rename_i empty; simp [Ordered.last, empty]
        · rename_i some'; have := List.length_pos_iff.2 some'; omega
      · obtain ⟨o', held, rest⟩ := runs.replies reply member; exact ⟨o', List.mem_cons_of_mem _ held, rest⟩
    · simp only [Protocol.Process.append] at member
      split at member
      · exact List.mem_cons_of_mem _ (sim.received o (.inr (.inr ⟨id, process, held', member⟩)))
      · rcases List.mem_append.1 member with member | member
        · exact List.mem_cons_of_mem _ (sim.received o (.inr (.inr ⟨id, process, held', member⟩)))
        · cases List.mem_singleton.1 member; exact List.mem_cons_self ..

include reserved in
/-- Each step of the code is one of the protocol, or none. -/
theorem simulates_step (clones : Clones clone) (gap : Protocol.Gap s) {t' : State V} (step : Step value code clone t t') : Follow value code t' s := by
  cases step with
  | opening id files n file read next opening =>
    simp only [log_rs.File.opening, ok.injEq] at opening
    subst opening
    have named := next_name_eq inv reserved sim read next
    refine ⟨_, layout, .inr (.opening id ⟨s.files.next, s.files.next, [], id⟩ rfl), { sim with requests := fun request member => ?_, received := fun o member => ?_ }⟩
    · rcases List.mem_cons.1 member with rfl | member
      · exact ⟨_, List.mem_cons_self .., rfl, by rw [inv.next]; exact named, by rw [inv.next]; exact named, rfl⟩
      · obtain ⟨w, held, rest⟩ := sim.requests request member; exact ⟨w, List.mem_cons_of_mem _ held, rest⟩
    · rcases member with member | ⟨w, member, inside⟩ | member
      · exact sim.received o (.inl member)
      · rcases List.mem_cons.1 member with rfl | member
        · simp at inside
        · exact sim.received o (.inr (.inl ⟨w, member, inside⟩))
      · exact sim.received o (.inr (.inr member))
  | opened id files n n' file blobs log free opening answer read next next' opened =>
    exact opened_step inv sim free reserved opening answer read next next' opened
  | create id file sent free => exact create_step sim sent free
  | put file sent => exact put_step inv reserved sim sent
  | delete n sent => exact delete_step inv sim sent
  | poll id process now action log held idle polled => have := poll_step inv sim clones held idle polled; cases action <;> exact this
  | created id process n file log held action answer created => exact created_step inv sim held action answer created
  | «exists» id process n file log held action there exists_ => exact exists_step inv sim held action there exists_
  | missing id p n held action =>
    obtain ⟨process, held', runs⟩ := sim.process held
    refine ⟨s, layout, .inl rfl, sim.stay held' { runs with action := .inr ?_ }⟩
    have := runs.action; rwa [action] at this
  | compact id process files log held idle compact => exact compact_step inv sim clones gap held idle reserved compact
  | compacted id process files now names blobs log held parts stored compacted => exact compacted_step inv reserved sim held parts stored compacted
  | read id p page held less events isCurrent =>
    obtain ⟨process, held', runs⟩ := sim.process held
    refine ⟨_, layout, .inr (.read id process page held' (runs.log.position ▸ less) (runs.log.events ▸ events) (runs.log.position ▸ isCurrent)),
      sim.set held' { runs with log := { runs.log with }, pages := congrArg _ runs.pages } fun _ member => member⟩
  | page id p page position held there same durable =>
    obtain ⟨process, held', runs⟩ := sim.process held
    have := (is_durable_ok durable).2
    exact ⟨_, layout, .inr (.page id process page held' (runs.pages ▸ there) (by rw [← same, ← runs.log.durable]; exact this)),
      { sim with pages := congrArg _ sim.pages }⟩
  | compute batch page next values computed =>
    exact ⟨_, layout, .inr (.compute batch page next values (by rw [← sim.pages]; exact computed)), { sim with batches := congrArg _ sim.batches }⟩
  | append id process batch batch' time now result log held isBatch from' ids appended => have := append_step inv sim held isBatch from' ids appended; cases result <;> exact this
  | reply id p batch position held there durable last =>
    obtain ⟨process, held', runs⟩ := sim.process held
    have durable := (is_durable_ok durable).2
    rw [runs.log.durable] at durable
    obtain ⟨o, held, same, place⟩ := runs.replies _ there
    simp only at same place
    obtain ⟨known, inv'⟩ := inv.processes id process held'
    have less : o.last ≤ process.durable := by
      split at place
      · omega
      · rename_i some'
        have := inv'.replies o held
        rw [Protocol.Ordered.Invariant, ite_eq_right some'] at this
        have bounds := inv'.bounds inv.chain this
        refine bounds.2.2.2.2 fun pending => ?_
        have := bounds.2.2.2.1 pending; omega
    refine ⟨_, layout, .inr (.reply id process o held' held less fun empty => ?_), { sim with replies := fun reply member => ?_ }⟩
    · rw [ite_eq_left empty] at place; rw [← place, same]; exact last (same ▸ empty)
    · rcases List.mem_cons.1 member with rfl | member
      · exact ⟨o, List.mem_cons_self .., same, place⟩
      · obtain ⟨o', held, rest⟩ := sim.replies reply member; exact ⟨o', List.mem_cons_of_mem _ held, rest⟩

end

end Locket.Code
