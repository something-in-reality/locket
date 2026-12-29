import Locket.Refinement

/-!
# Names of compactions

A name of a file is that of one write, one opening or one file of one compaction.
-/

namespace Locket.Protocol

variable {code : String → Component} {s : State} {process : Process}

/-- What a process has reserved is the range of its own write, and it runs one compaction with it. -/
structure Reserved (s : State) : Prop where
  owner : ∀ id p start last, s.processes id = some p → p.reserved = some (start, last) →
    ∃ file, (file ∈ s.chain ∨ p.write = some file) ∧ file.process = id ∧ file.last = last
  running : ∀ part ∈ s.requests.parts, ∀ file ∈ s.chain, file.last = part.1.last → ∀ p start, s.processes file.process = some p →
    p.reserved = some (start, part.1.last) → p.running = some part.1
  one : ∀ a ∈ s.requests.parts, ∀ b ∈ s.requests.parts, a.1.last = b.1.last → a.1 = b.1

theorem chain_last {files : List File} (chain : Chain files) {a b : File} (ha : a ∈ files) (hb : b ∈ files) (same : a.last = b.last) : a = b := by
  have := (chain_bounds chain).1 a ha; have := (chain_bounds chain).1 b hb
  exact chain_unique chain ha hb (by omega) (by omega)

/-- A process changes. It has the same reservation and compaction, or none. -/
theorem Reserved.set (r : Reserved s) {id : Nat} (process' : Process) (old : s.processes id = some process ∨ process.reserved = none)
    (write : ∀ file, process.write = some file → file ∈ s.chain ∨ process'.write = some file)
    (reserved : process'.reserved = none ∨ process'.reserved = process.reserved ∧ process'.running = process.running)
    {s' : State} (chain : s'.chain = s.chain) (parts : s'.requests.parts = s.requests.parts)
    (processes : ∀ other, s'.processes other = if other = id then some process' else s.processes other) : Reserved s' := by
  constructor
  · intro other p start last held h
    rw [processes] at held
    rw [chain]
    split at held
    · rename_i same
      cases held
      rcases reserved with none | ⟨same', _⟩
      · rw [none] at h; cases h
      · rw [same'] at h
        rcases old with old | none
        · obtain ⟨file, there, rest⟩ := r.owner id process start last old h
          exact ⟨file, there.elim .inl (write file), same ▸ rest⟩
        · rw [none] at h; cases h
    · exact r.owner other p start last held h
  · rw [chain, parts]
    intro part member file there same p start held h
    rw [processes] at held
    split at held
    · rename_i equal
      cases held
      rcases reserved with none | ⟨same', running⟩
      · rw [none] at h; cases h
      · rw [same'] at h
        rcases old with old | none
        · rw [running]; exact r.running part member file there same process start (equal ▸ old) h
        · rw [none] at h; cases h
    · exact r.running part member file there same p start held h
  · rw [parts]; exact r.one

theorem Reserved.step {s' : State} (r : Reserved s) (inv : Invariant code s) (step : Step code s s') : Reserved s' := by
  have change : ∀ {id process process'}, s.processes id = some process → process'.write = process.write →
      process'.reserved = process.reserved → process'.running = process.running → Reserved (s.set id process') := by
    intro id process process' held write reserved running
    exact r.set process' (.inl held) (fun file h => .inr (write.trans h)) (.inr ⟨reserved, running⟩) rfl rfl fun _ => rfl
  cases step with
  | opening | delete | page | compute | reply => exact ⟨r.owner, r.running, r.one⟩
  | put => exact ⟨r.owner, r.running, r.one⟩
  | opened id name c writes =>
    exact r.set (process := { log := [], durable := 0, pending := [], position := 0, compacted := 0, names := [] }) _ (.inr rfl)
      (fun _ h => by cases h) (.inl rfl) rfl rfl fun _ => rfl
  | create file sent free =>
    refine ⟨fun id p start last held h => ?_, fun part member other there same p start held h => ?_, r.one⟩
    · obtain ⟨other, there, rest⟩ := r.owner id p start last held h
      refine ⟨other, there.imp_left fun there => ?_, rest⟩
      dsimp only; split
      · exact List.mem_append_left _ there
      · exact there
    · have old : other ∈ s.chain := by
        dsimp only at there
        split at there
        · rename_i last
          rcases List.mem_append.1 there with there | there
          · exact there
          · cases List.mem_singleton.1 there
            obtain ⟨g, held', _, last'⟩ := (inv.parts part member).1.reserved
            have := (chain_bounds inv.chain).1 g held'
            have untaken : ¬ ∃ other ∈ s.chain, other.first = file.first := fun ⟨other, member, same⟩ => by
              have := (chain_bounds inv.chain).1 other member; omega
            have := ((inv.requests file sent).resolve_left untaken).1.2.1
            omega
        · exact there
      exact r.running part member other old same p start held h
  | created id process file held write stored =>
    refine r.set (process.created file) (.inl held) (fun other h => .inl ?_) (.inr ⟨rfl, rfl⟩) rfl rfl fun _ => rfl
    rw [write] at h; cases h
    obtain ⟨known, inv'⟩ := inv.processes id process held
    exact (inv.stored file stored).resolve_right fun h => (inv'.write file write).2.2.2.1 h.1
  | «exists» id process file other held write stored same opening =>
    refine r.set (process.created file) (.inl held) (fun g h => .inl ?_) (.inr ⟨rfl, rfl⟩) rfl rfl fun _ => rfl
    rw [write] at h; cases h
    obtain ⟨known, inv'⟩ := inv.processes id process held
    have there := (inv.stored other (inv.files.1 other stored)).resolve_right fun h => opening h.1
    have ⟨sent, _, _, opening', _⟩ := inv'.write file write
    exact inv.same file sent other there same opening' opening ▸ there
  | write id process count file held none =>
    exact r.set { process with write := some file } (.inl held) (fun other h => by rw [none] at h; cases h) (.inr ⟨rfl, rfl⟩) rfl rfl fun _ => rfl
  | reserve id process start last file held none free less position less' equal =>
    refine ⟨fun other p start' last' held' h => ?_, fun part member g there same p start' held' h => ?_, r.one⟩
    · simp only [State.set] at held'
      split at held'
      · rename_i same; cases held'; cases h; exact ⟨file, .inr rfl, by rw [equal]; exact same.symm, by rw [equal]; rfl⟩
      · exact r.owner other p start' last' held' h
    · simp only [State.set] at held'
      split at held'
      · rename_i own
        cases held'
        simp only [Option.some.injEq, Prod.mk.injEq] at h
        obtain ⟨known, inv'⟩ := inv.processes id process held
        obtain ⟨rest, isPrefix⟩ := inv'.isPrefix
        have count := (inv.parts part member).1.count
        obtain ⟨g', there', first, last'⟩ := (inv.parts part member).1.reserved
        cases chain_last inv.chain there there' (same.trans last'.symm)
        have there : g ∈ s.chain := there
        rw [← isPrefix] at there
        rcases List.mem_append.1 there with known' | later
        · have := (chain_bounds (chain_prefix (isPrefix ▸ inv.chain))).1 g known'
          have := inv'.durable; omega
        · have := inv'.unknown g (by rw [← isPrefix]; simpa using later) own fun opening => by have := opening.1; omega
          rw [none] at this; cases this
      · exact r.running part member g there same p start' held' h
  | compact id process c held idle reserved durable count names keeps =>
    obtain ⟨start, reserved, less⟩ := reserved
    obtain ⟨known, inv'⟩ := inv.processes id process held
    obtain ⟨file, there, own, last⟩ := r.owner id process start c.last held reserved
    have there : file ∈ s.chain := there.resolve_right fun write => by
      have := (inv'.write file write).2.2.1.1; have := (inv'.write file write).2.2.1.2.1; omega
    have other : ∀ part ∈ s.requests.parts, part.1.last ≠ c.last := by
      intro part member same
      have := r.running part member file there (last.trans same.symm) process start (own ▸ held) (same ▸ reserved)
      rw [idle] at this; cases this
    have mem : ∀ part ∈ (List.range c.count).map (c, ·) ++ s.requests.parts, part.1 = c ∨ part ∈ s.requests.parts := by
      intro part member
      rcases List.mem_append.1 member with member | member
      · obtain ⟨_, _, rfl⟩ := List.mem_map.1 member; exact .inl rfl
      · exact .inr member
    refine ⟨fun other p start' last' held' h => ?_, fun part member g there' same p start' held' h => ?_, fun a ha b hb same => ?_⟩
    · simp only [State.set] at held'
      split at held'
      · rename_i same; cases held'; subst same; exact r.owner other process start' last' held h
      · exact r.owner other p start' last' held' h
    · simp only [State.set] at held'
      rcases mem part member with equal | member
      · rw [equal] at same ⊢
        cases chain_last inv.chain there there' (last.trans same.symm)
        rw [ite_eq_left own] at held'
        cases held'; rfl
      · split at held'
        · rename_i own'
          cases held'
          have := r.running part member g there' same process start' (own' ▸ held) h
          rw [idle] at this; cases this
        · exact r.running part member g there' same p start' held' h
    · rcases mem a ha with ha' | ha' <;> rcases mem b hb with hb' | hb'
      · rw [ha', hb']
      · exact absurd (same.symm.trans (ha' ▸ rfl)) (other b hb')
      · exact absurd (same.trans (hb' ▸ rfl)) (other a ha')
      · exact r.one a ha' b hb' same
  | compacted id process c held =>
    exact r.set { process with reserved := none, running := none, names := process.names.filter (c.start ≤ ·) } (.inl held) (fun other h => .inr h) (.inl rfl) rfl rfl fun _ => rfl
  | read id process page held => exact change held rfl rfl rfl
  | append id process batch held => exact change held rfl rfl rfl
  | «repeat» id process ordered held => exact change held rfl rfl rfl

theorem reserved (reachable : Reachable code s) : Reserved s := by
  induction reachable with
  | start => constructor <;> simp
  | step _ _ reachable step ih => exact ih.step (invariant reachable) step

/-- A name in the range of a compaction is not that of a write or an opening. -/
theorem Invariant.name (inv : Invariant code s) {part : Compaction × Nat} (sent : part ∈ s.requests.parts) {file : File}
    (stored : file ∈ s.stored.writes) : ¬ (part.1.start ≤ file.first ∧ file.first ≤ part.1.last) := by
  rintro ⟨left, right⟩
  obtain ⟨g, there, first, last⟩ := (inv.parts part sent).1.reserved
  obtain ⟨other, member, same⟩ : ∃ other ∈ s.chain, other.first = file.first := by
    rcases inv.stored file stored with member | ⟨_, _, taken⟩
    · exact ⟨file, member, rfl⟩
    · exact taken
  have := (chain_bounds inv.chain).1 other member
  cases chain_unique inv.chain there member (by omega) (by omega); omega

/-- The ranges of two compactions are apart. -/
theorem Invariant.apart (inv : Invariant code s) (r : Reserved s) {a b : Compaction × Nat} (ha : a ∈ s.requests.parts)
    (hb : b ∈ s.requests.parts) (left : a.1.start ≤ b.1.last) (right : b.1.start ≤ a.1.last) : a.1 = b.1 := by
  obtain ⟨f, hf, firstf, lastf⟩ := (inv.parts a ha).1.reserved
  obtain ⟨g, hg, firstg, lastg⟩ := (inv.parts b hb).1.reserved
  cases chain_unique inv.chain hf hg (by omega) (by omega)
  exact r.one a ha b hb (lastf.symm.trans lastg)

/-- A process has no event in what it has reserved. -/
def Gap (s : State) : Prop := ∀ id p start last, s.processes id = some p → p.reserved = some (start, last) →
  start < last ∧ ∀ event ∈ p.events, event.2 ≤ start ∨ last < event.2

theorem Gap.step {s' : State} (gap : Gap s) (inv : Invariant code s) (step : Step code s s') : Gap s' := by
  have set : ∀ {id process} (process' : Process), s.processes id = some process →
      (∀ start last, process'.reserved = some (start, last) → start < last ∧ ∀ event ∈ process'.events, event.2 ≤ start ∨ last < event.2) →
      ∀ other p start last, (s.set id process').processes other = some p → p.reserved = some (start, last) →
        start < last ∧ ∀ event ∈ p.events, event.2 ≤ start ∨ last < event.2 := by
    intro id process process' _ new other p start last held h
    simp only [State.set] at held
    split at held
    · cases held; exact new start last h
    · exact gap other p start last held h
  have known : ∀ {id process}, s.processes id = some process → ∀ event ∈ process.events, event.2 ≤ process.position := by
    intro id process held event member
    obtain ⟨known, inv'⟩ := inv.processes id process held
    exact inv'.event_bounds inv.chain ((inv'.keeps_events inv.valid).1.subset member)
  have write : ∀ {id process} {file : File}, s.processes id = some process → process.write = some file →
      (process.created file).events = process.events := by
    intro id process file held write
    obtain ⟨known, inv'⟩ := inv.processes id process held
    obtain ⟨_, _, _, _, _, rest, pending, _⟩ := inv'.write file write
    simp [Process.created, Process.events, pending, historyOf_append, log_append]
  cases step with
  | opening | create | put | delete | page | compute | reply => exact gap
  | opened id name c writes =>
    intro other p start last held h
    simp only [State.set] at held
    split at held
    · cases held; cases h
    · exact gap other p start last held h
  | created id process file held write' =>
    exact set _ held fun start last h => by rw [write held write']; exact gap id process start last held h
  | «exists» id process file other held write' =>
    exact set _ held fun start last h => by rw [write held write']; exact gap id process start last held h
  | write id process count file held => exact set _ held fun start last h => gap id process start last held h
  | reserve id process start last file held none free less position less' =>
    exact set _ held fun start' last' h => by
      cases h; exact ⟨less', fun event member => .inl (Nat.le_trans (known held event member) position)⟩
  | compact id process c held idle reserved durable count names keeps =>
    refine set _ held fun start last h => ⟨(gap id process start last held h).1, fun event member => (gap id process start last held h).2 event ?_⟩
    simp only [Process.compact, Process.events, List.mem_append] at member ⊢
    rcases member with (member | member) | member
    · exact .inl (List.mem_filter.1 (keeps.1.subset member)).1
    · exact .inl (List.mem_filter.1 member).1
    · exact .inr member
  | compacted id process c held => exact set _ held nofun
  | read id process page held => exact set _ held fun start last h => gap id process start last held h
  | «repeat» id process ordered held => exact set _ held fun start last h => gap id process start last held h
  | append id process batch held =>
    refine set _ held fun start last h => ⟨(gap id process start last held h).1, fun event member => ?_⟩
    obtain ⟨known, inv'⟩ := inv.processes id process held
    have bound := (inv'.reserved start last h).2.1
    simp only [Process.append, Process.events] at member
    split at member
    · exact (gap id process start last held h).2 event member
    · rw [historyOf_append, log_append, ← List.append_assoc] at member
      rcases List.mem_append.1 member with member | member
      · exact (gap id process start last held h).2 event member
      · have := (mem_ordered member).1; dsimp only at this; omega

theorem gap (reachable : Reachable code s) : Gap s := by
  induction reachable with
  | start => intro id p _ _ held; cases held
  | step _ _ reachable step ih => exact ih.step (invariant reachable) step

end Locket.Protocol
