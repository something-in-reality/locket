import Locket.Names

/-!
# Apps

A host reads the state of an app and the events that it handles, and calls the component with the first event that the app has not
handled. By `Reads.computed`, the batch of this call is one of the protocol. It is computed from the pages that the host has
received, which can be from several processes.
-/

namespace Locket.Protocol

variable {code : String → Component} {log : Log} {history before after : History}

/-- What a host has received is consistent. -/
theorem consistent {s : State} (reachable : Reachable code s) : Consistent code (· ∈ s.pages) :=
  ⟨s.history, s.history, (invariant reachable).valid, List.prefix_refl _, fun page member => ((invariant reachable).pages page member).2⟩

/-! ## The state of an app -/

/-- Without a deployment, only a call publishes the position of a type. -/
theorem published_call {transaction : Transaction} (quiet : ∀ event ∈ transaction.run code log, event.key ≠ ["configuration"])
    {name : String} {type : Key} {value : Value} (member : ⟨["handled", name] ++ type, some value⟩ ∈ transaction.run code log) :
    ∃ position earlier, value = .position position ∧ log.handled name type = some earlier ∧ earlier < position := by
  have h := published member
  cases transaction with
  | deploy c =>
    simp only [Transaction.run] at member quiet
    split at member <;> simp_all
  | observe => obtain ⟨type, observed_, _, h⟩ := h; simp [observed] at h observed_; simp_all
  | answer => obtain ⟨_, _, _, _, h | h⟩ := h <;> simp at h
  | call name' request =>
    rcases h with ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨app, type', input, position, next, h⟩
    · simp only [App.may, decide_eq_true_eq] at h
      simp [Locket.reserved] at h
    · simp at h
    · obtain ⟨_, _, handled, found, less⟩ := next_eq_some next
      simp at h
      obtain ⟨⟨rfl, rfl⟩, rfl⟩ := h
      exact ⟨position, handled, rfl, found, less⟩

/-- While no configuration is published, the position of a type is one that the app had before, or a later one. -/
theorem handled_back (valid : Valid code (before ++ after)) (other : ∀ event ∈ after.log, event.1.key ≠ ["configuration"])
    {name : String} {type : Key} {handled : Nat} (h : (History.log (before ++ after)).handled name type = some handled) :
    ∃ earlier, before.log.handled name type = some earlier ∧ earlier ≤ handled := by
  induction after using append_induction generalizing handled with
  | nil => rw [List.append_nil] at h; exact ⟨handled, h, Nat.le_refl _⟩
  | append after last ih =>
    rw [← List.append_assoc] at valid h
    obtain ⟨valid', run, less⟩ := valid_append.1 valid
    rw [events_append] at other
    have ih := fun {handled} => @ih valid' (fun event member => other event (List.mem_append_left _ member)) handled
    by_cases published : ∃ event ∈ last.events, event.key = ["handled", name] ++ type
    · -- The position is that of a call, which has handled a later event.
      obtain ⟨index, place, current⟩ : ∃ value place, Log.current (History.log (before ++ after ++ [last])) (["handled", name] ++ type) = some (value, place) := by
        rcases handled_eq_some h with ⟨place, h⟩ | h <;> exact ⟨_, _, h⟩
      have ⟨member, latest⟩ := (current_eq_some (sorted valid)).1 current
      obtain ⟨event, inside, same⟩ := published
      have inLast : (⟨["handled", name] ++ type, some index⟩, place) ∈ last.events.zipIdx last.position := by
        rw [events_append, List.mem_append] at member
        refine member.resolve_left fun member => ?_
        obtain ⟨i, bound, equal⟩ := List.mem_iff_getElem.1 inside
        have := less _ member
        have := latest event (last.position + i) (by
          rw [events_append]; exact List.mem_append_right _ (List.mem_iff_getElem.2 ⟨i, by simpa using bound, by simp [equal]⟩)) same
        simp only at *; omega
      have inside := List.fst_mem_of_mem_zipIdx inLast
      rw [run] at inside
      have quiet : ∀ event ∈ last.events, event.key ≠ ["configuration"] := fun event member => by
        obtain ⟨i, bound, equal⟩ := List.mem_iff_getElem.1 member
        exact other (event, last.position + i) (List.mem_append_right _ (List.mem_iff_getElem.2 ⟨i, by simpa using bound, by simp [equal]⟩))
      have facts := published_call (run ▸ quiet) inside
      obtain ⟨position, old, equal, held, later⟩ := facts
      obtain ⟨earlier, first, before'⟩ := ih held
      refine ⟨earlier, first, ?_⟩
      unfold Log.handled at h
      rw [current, equal] at h
      cases h; omega
    · have : Log.handled (History.log (before ++ after ++ [last])) name type = Log.handled (History.log (before ++ after)) name type := by
        unfold Log.handled
        rw [current_append fun event member same => published ⟨event, member, same⟩]
      exact ih (this ▸ h)

/-- What the events of the state contain. -/
theorem state_values (valid : Valid code history) : ∀ event ∈ history.log,
    (event.1.key.head? = some "configuration" → event.1.key = ["configuration"]) ∧
      (event.1.key.head? = some "handled" → ∀ value, event.1.value = some value → value = .start ∨ ∃ position, value = .position position) := by
  refine valid_induction (by simp [History.log]) (fun history position transaction _ _ ih => ?_) valid
  rw [events_append]
  rintro ⟨event, place⟩ member
  rcases List.mem_append.1 member with member | member
  · exact ih _ member
  have h := published (List.fst_mem_of_mem_zipIdx member)
  cases transaction with
  | deploy c =>
    rcases h.2 with rfl | h
    · simp
    · rcases begin_published h with ⟨_, rfl, _⟩ | ⟨none, head⟩
      · simp
      · simp only at none head ⊢; rw [none]; exact ⟨fun same => by simp [same] at head, nofun⟩
  | observe host events =>
    obtain ⟨type, observed_, rest, h⟩ := h
    have head : event.key.head? = some type := by rw [← h]; rfl
    simp only [Locket.observed, List.mem_cons, List.not_mem_nil, or_false] at observed_
    simp only [head]
    rcases observed_ with rfl | rfl | rfl <;> exact ⟨fun same => absurd same (by decide), fun same => absurd same (by decide)⟩
  | answer =>
    obtain ⟨_, _, _, head, h | rfl⟩ := h
    · simp only at h ⊢; rcases (by simpa using h : _ ∨ _) with h | h <;> simp [h]
    · simp only at head ⊢; exact ⟨fun same => by simp [same] at head, nofun⟩
  | call =>
    rcases h with ⟨_, h⟩ | ⟨_, _, rfl⟩ | ⟨_, _, _, _, _, rfl⟩
    · simp only [App.may, decide_eq_true_eq, List.all_eq_true] at h
      simp only
      have other : ∀ word ∈ Locket.reserved, event.key.head? ≠ some word := h.2
      exact ⟨fun same => absurd same (other _ (by simp [Locket.reserved])), fun same => absurd same (other _ (by simp [Locket.reserved]))⟩
    · simp
    · simp

theorem mem_of_lookup {α} {name : String} {value : α} : ∀ {list : List (String × α)}, list.lookup name = some value → (name, value) ∈ list
  | (other, _) :: list, h => by
    rw [List.lookup_cons] at h
    split at h
    · rename_i same; cases eq_of_beq same; cases h; simp
    · exact List.mem_cons_of_mem _ (mem_of_lookup h)

/-- Every type that an app of the current configuration handles has a position. -/
theorem begun (valid : Valid code history) : ∀ name app, history.log.configuration.apps.lookup name = some app → ∀ type ∈ app.handles,
    (history.log.value (["handled", name] ++ type)).isSome := by
  refine valid_induction (by simp [History.log, Log.configuration, Log.value, Log.current]) (fun history position transaction valid less ih => ?_) valid
  intro name app found type handles
  by_cases quiet : ∀ event ∈ transaction.run code history.log, event.key ≠ ["configuration"]
  · have same : Log.configuration (History.log (history ++ [⟨position, transaction, transaction.run code history.log⟩])) = history.log.configuration :=
      configuration_other quiet
    have states := fun event member => (published_states quiet (event := event) member (name :: type)).1
    exact (isSome_append fun event member key => (states event member key).1).2 (.inl (ih name app (same ▸ found) type handles))
  · obtain ⟨event, quiet⟩ := Classical.not_forall.1 quiet
    obtain ⟨member, key⟩ := Classical.not_imp.1 quiet
    have key := Classical.not_not.1 key
    obtain ⟨c, rfl⟩ := only_deploy member key
    have run : Transaction.run code history.log (.deploy c) = ⟨["configuration"], some (.configuration c)⟩ :: c.begin history.log := by
      simp only [Transaction.run] at member ⊢; split at member
      · rename_i h; rw [ite_eq_left h]
      · simp at member
    have current : Log.current (History.log (history ++ [⟨position, .deploy c, Transaction.run code history.log (.deploy c)⟩])) ["configuration"] =
        some (.configuration c, position) := by
      refine (current_eq_some (sorted (valid_append.2 ⟨valid, rfl, less⟩))).2 ⟨?_, fun event later member key => ?_⟩
      · rw [events_append, run]; simp
      · rw [events_append, run, List.mem_append] at member
        rcases member with member | member
        · exact Nat.le_of_lt (less _ member)
        · simp only [List.zipIdx_cons, List.mem_cons, Prod.mk.injEq] at member
          rcases member with ⟨_, rfl⟩ | member
          · exact Nat.le_refl _
          · exact absurd key (begin_other (List.fst_mem_of_mem_zipIdx member))
    have found : c.apps.lookup name = some app := by unfold Log.configuration Log.value at found; rw [current] at found; exact found
    have listed : (["handled", name] ++ type) ∈ (c.apps.flatMap fun (name, app) => app.handles.map (["handled", name] ++ ·)).eraseDups :=
      List.mem_eraseDups.2 (List.mem_flatMap.2 ⟨(name, app), mem_of_lookup found, List.mem_map.2 ⟨type, handles, rfl⟩⟩)
    refine (isSome_append fun event member key => ?_).2 ?_
    · simp only [run, List.mem_cons] at member
      rcases member with rfl | member
      · simp
      · simp only [Configuration.begin, List.mem_append, List.mem_map, List.mem_filter] at member
        rcases member with ⟨_, _, rfl⟩ | ⟨old, ⟨_, h⟩, rfl⟩
        · simp
        · simp only [decide_eq_true_eq] at h key; exact absurd (key ▸ listed) h.2.2.1
    · by_cases before : (history.log.value (["handled", name] ++ type)).isSome
      · exact .inl before
      · refine .inr ⟨⟨["handled", name] ++ type, some .start⟩, ?_, rfl⟩
        simp only [run, List.mem_cons, Configuration.begin, List.mem_append, List.mem_map, List.mem_filter]
        exact .inr (.inl ⟨_, ⟨listed, by simpa using before⟩, rfl⟩)

/-! ## The loop of a host -/

/-- An app that a host has loaded under the configuration at a position. -/
structure Loaded where
  (name : String) (app : App) (configuration : Nat)

/-- The host has loaded the app from a configuration that it has received. -/
def Loaded.From (loaded : Loaded) (pages : Page → Prop) : Prop := ∃ page c, pages page ∧
  (⟨["configuration"], some (.configuration c)⟩, loaded.configuration) ∈ page.log ∧ c.apps.lookup loaded.name = some loaded.app

/-- The configuration is current, and no call of the app has failed under it. -/
def Loaded.IsCurrent (loaded : Loaded) (log : Log) : Prop := (log.current ["configuration"]).map (·.2) = some loaded.configuration ∧
  ∀ type ∈ loaded.app.handles, log.value (["failed", loaded.name] ++ type) = none

/-- The keys of the state of an app. -/
def Loaded.states (loaded : Loaded) : List Key := ["configuration"] :: loaded.app.handles.flatMap fun type =>
  [["handled", loaded.name] ++ type, ["failed", loaded.name] ++ type]

/-- The first event that the app has not handled as of `state`, and its type. -/
def Loaded.next (loaded : Loaded) (state events : Log) : Option (Key × Event × Nat) := state.next events loaded.name loaded.app []

/-- When a host reads the events after the position `after`: the app has handled those up to it, and all that the host has. -/
structure Loaded.Waits (loaded : Loaded) (state events : Log) (read after : Nat) : Prop where
  isCurrent : loaded.IsCurrent state
  ended : loaded.next state events = none
  handled : ∀ type ∈ loaded.app.handles, ∃ handled, state.handled loaded.name type = some handled ∧ after ≤ max read handled
  less : read ≤ after

/-- What a host has read: the last page with the state, and the events of the last page after a position, up to `read`. `keeps`
selects the keys that it reads, and `waits` says when it reads after which position. -/
inductive Reads (pages : Page → Prop) (keeps : Key → Bool) (waits : Log → Log → Nat → Nat → Prop) : Page → Log → Nat → Prop
  | start (state) : pages state → state.isCurrent → Reads pages keeps waits state [] 0
  | state (state next events read) : Reads pages keeps waits state events read → pages next → next.isCurrent →
      state.position ≤ next.position → Reads pages keeps waits next events read
  | events (state page events read after) : Reads pages keeps waits state events read → waits state.log events read after →
      pages page → after ≤ page.position →
      Reads pages keeps waits state (page.log.filter fun event => after < event.2 ∧ keeps event.1.key) page.position

variable {pages : Page → Prop} {keeps : Key → Bool} {waits : Log → Log → Nat → Nat → Prop} {state : Page} {events : Log} {read : Nat} {loaded : Loaded}

theorem next_eq_none {expired : List Nat} {name : String} {app : App} : log.next events name app expired = none ↔
    ∀ event ∈ events, ∀ type ∈ app.handles, received name type <+: event.1.key → ∀ handled, log.handled name type = some handled →
      (event.2 ∈ expired → log.isCurrent event.1 event.2) → event.2 ≤ handled := by
  unfold Log.next
  simp only [List.findSome?_eq_none_iff, ite_eq_right_iff, reduceCtorEq, imp_false, not_and, List.isPrefixOf_iff_prefix,
    Option.any_eq_true, decide_eq_true_eq]
  constructor
  · rintro h ⟨event, position⟩ member type handles isPrefix handled found current
    exact Nat.le_of_not_lt fun less => h _ member type handles isPrefix ⟨handled, found, less⟩ current
  · rintro h ⟨event, position⟩ member type handles isPrefix ⟨handled, found, less⟩ current
    exact absurd (h _ member type handles isPrefix handled found current) (Nat.not_le.2 less)

/-- The state at a position is that of the entries up to it. -/
theorem shows_split (valid : Valid code history) {durable : History} {page : Page} (shows : page.Shows history durable) (current : page.isCurrent) :
    ∃ before after, history = before ++ after ∧ before.log = upto page.position history.log ∧ page.log.current = before.log.current := by
  have ⟨keeps, between⟩ := shows.2.2 current
  obtain ⟨before, after, split, same, _⟩ := split_entries valid between
  exact ⟨before, after, split, same, by rw [same, keeps_current keeps]⟩

/-- While a configuration remains current, the progress of an app does not decrease from one page to a later one. -/
theorem handled_later (valid : Valid code history) {durable : History} {page next : Page} (shows : page.Shows history durable)
    (shows' : next.Shows history durable) (current : page.isCurrent) (current' : next.isCurrent) (less : page.position ≤ next.position)
    {configuration : Nat} (old : configuration ≤ page.position)
    (same : (next.log.current ["configuration"]).map (·.2) = some configuration) {name : String} {type : Key} {handled : Nat}
    (h : next.log.handled name type = some handled) : ∃ earlier, page.log.handled name type = some earlier ∧ earlier ≤ handled := by
  obtain ⟨all, rest, rfl, upto_, equal⟩ := shows_split valid shows' current'
  have valid' := valid_prefix valid
  have between : Between page.position all := fun entry member => (shows.2.2 current).2 entry (List.mem_append_left _ member)
  obtain ⟨before, after, rfl, upto', later⟩ := split_entries valid' between
  have equal' : page.log.current = before.log.current := by
    rw [keeps_current (shows.2.2 current).1, upto', upto_]
    congr 1
    simp only [upto, List.filter_filter]; exact List.filter_congr fun event _ => by simp; omega
  unfold Log.handled at h ⊢
  rw [equal] at h same
  rw [equal']
  obtain ⟨⟨value, place⟩, found, rfl⟩ := Option.map_eq_some_iff.1 same
  refine handled_back valid' (fun event member key => ?_) h
  have := ((current_eq_some (sorted valid')).1 found).2 event.1 event.2 (by rw [log_append]; exact List.mem_append_right _ member) key
  have := later event member; simp only at old; omega

/-- The event at the position of the configuration is the configuration. -/
theorem Loaded.From.only (from_ : loaded.From pages) (consistent : Consistent code pages) {page : Page} (known : pages page) :
    page.log.Sorted ∧ ∀ event ∈ page.log, event.2 = loaded.configuration →
      ∃ c, event.1 = ⟨["configuration"], some (.configuration c)⟩ ∧ c.apps.lookup loaded.name = some loaded.app := by
  obtain ⟨history, durable, valid, _, shows⟩ := consistent
  obtain ⟨other, c, known', member, found⟩ := from_
  have inside : ∀ page, pages page → page.log.Sublist history.log := fun page known => by
    rw [(shows page known).1]; exact List.filter_sublist.trans List.filter_sublist
  refine ⟨sorted_sublist (inside _ known) (sorted valid), fun event member' same => ⟨c, ?_, found⟩⟩
  rw [unique (sorted valid) ((inside _ known).mem member') ((inside _ known').mem member) same]

/-- A host has read every event that a type of the app receives and that it has not handled, up to `read`. -/
theorem Reads.seen (consistent : Consistent code pages) (only : ∀ page events read after, pages page → waits page.log events read after → loaded.Waits page.log events read after)
    (keep : ∀ type ∈ loaded.app.handles, ∀ key, received loaded.name type <+: key → keeps key)
    (reads : Reads pages keeps waits state events read) : pages state ∧ state.isCurrent ∧ (events = [] ∧ read = 0 ∨
      loaded.configuration ≤ state.position ∧ ∃ page after, Received pages page ∧ page.position = read ∧
        events = page.log.filter (fun event => after < event.2 ∧ keeps event.1.key) ∧ ∀ event ∈ page.log, event.2 ≤ after →
          ∀ type ∈ loaded.app.handles, received loaded.name type <+: event.1.key → ∀ handled, state.log.handled loaded.name type = some handled →
            (state.log.current ["configuration"]).map (·.2) = some loaded.configuration → event.2 ≤ handled) := by
  obtain ⟨history, durable, valid, isPrefix, shows⟩ := consistent
  induction reads with
  | start state known current => exact ⟨known, current, .inl ⟨rfl, rfl⟩⟩
  | state state next events read _ known current less ih =>
    obtain ⟨known', current', h | ⟨old, page, after, received_, position, same, h⟩⟩ := ih
    · exact ⟨known, current, .inl h⟩
    refine ⟨known, current, .inr ⟨by omega, page, after, received_, position, same, fun event member early type handles isPrefix handled found isCurrent => ?_⟩⟩
    obtain ⟨earlier, found', le⟩ := handled_later valid (shows _ known') (shows _ known) current' current less old isCurrent found
    refine Nat.le_trans (h event member early type handles isPrefix earlier found' ?_) le
    obtain ⟨all, rest, split, upto_, equal⟩ := shows_split valid (shows _ known) current
    obtain ⟨before, after', split', upto', equal'⟩ := shows_split valid (shows _ known') current'
    rw [equal] at isCurrent
    rw [equal']
    obtain ⟨⟨value, place⟩, found, equal⟩ := Option.map_eq_some_iff.1 isCurrent
    have ⟨member, last⟩ := (current_eq_some (by rw [upto_]; exact sorted_sublist List.filter_sublist (sorted valid))).1 found
    rw [upto_, mem_upto] at member
    simp only at equal
    refine Option.map_eq_some_iff.2 ⟨(value, place), (current_eq_some (by rw [upto']; exact sorted_sublist List.filter_sublist (sorted valid))).2 ⟨?_, ?_⟩, equal⟩
    · rw [upto', mem_upto]; exact ⟨member.1, by simp only; omega⟩
    · intro event later member' key
      rw [upto', mem_upto] at member'
      exact last event later (by rw [upto_, mem_upto]; exact ⟨member'.1, by have := member'.2; simp only at *; omega⟩) key
  | events state page events read after _ waits known less ih =>
    obtain ⟨known', current', h⟩ := ih
    have waits := only _ _ _ _ known' waits
    have ⟨isCurrent, ended, handled_, le⟩ := waits
    refine ⟨known', current', .inr ⟨?_, ?_⟩⟩
    · obtain ⟨all, rest, split, upto_, equal⟩ := shows_split valid (shows _ known') current'
      obtain ⟨⟨value, place⟩, found, same⟩ := Option.map_eq_some_iff.1 isCurrent.1
      rw [equal] at found
      have := ((current_eq_some (by rw [upto_]; exact sorted_sublist List.filter_sublist (sorted valid))).1 found).1
      rw [upto_, mem_upto] at this
      exact same ▸ this.2
    -- An event up to `after` is among those that the host has read, or up to the position that the type has.
    rcases h with ⟨rfl, rfl⟩ | ⟨old, last, start, received_, rfl, rfl, h⟩
    · refine ⟨page, after, .page _ known, rfl, rfl, fun event member early type handles isPrefix handled found _ => ?_⟩
      obtain ⟨handled', found', bound⟩ := handled_ type handles
      cases found.symm.trans found'
      omega
    · have early : ∀ event ∈ last.log, event.2 ≤ last.position := fun event member => by
        rw [(received_.shows valid shows).1] at member; exact (mem_upto.1 (List.mem_filter.1 member).1).2
      refine ⟨_, after, .then last page received_ known (by omega), rfl, ?_, fun event member early' type handles isPrefix handled found isCurrent' => ?_⟩
      · have none : last.log.filter (fun event => after < event.2 ∧ keeps event.1.key) = [] := List.filter_eq_nil_iff.2 fun event member => by
          have := early event member; simp; intros; omega
        rw [List.filter_append, List.filter_filter, none, List.nil_append]
        exact List.filter_congr fun event _ => by
          rw [Bool.eq_iff_iff]; simp only [decide_eq_true_eq, Bool.and_eq_true]; constructor
          · exact fun h => ⟨h, by omega⟩
          · exact (·.1)
      · obtain ⟨handled', found', bound⟩ := handled_ type handles
        cases found.symm.trans found'
        by_cases inside : last.position < event.2
        · omega
        have member : event ∈ last.log := by
          rcases List.mem_append.1 member with member | member
          · exact member
          · have := (List.mem_filter.1 member).2; simp at this; omega
        by_cases before' : event.2 ≤ start
        · exact h event member before' type handles isPrefix _ found isCurrent'
        · exact next_eq_none.1 ended event (List.mem_filter.2 ⟨member, by simpa using ⟨by omega, keep type handles _ isPrefix⟩⟩) type handles isPrefix _ found nofun

/-- The events that the app has not handled are not missing from what the host has read. So the first of them is the next one. -/
theorem Reads.next (consistent : Consistent code pages) (only : ∀ page events read after, pages page → waits page.log events read after → loaded.Waits page.log events read after)
    (keep : ∀ type ∈ loaded.app.handles, ∀ key, received loaded.name type <+: key → keeps key)
    (reads : Reads pages keeps waits state events read) (isCurrent : loaded.IsCurrent state.log) :
    (events = [] ∧ read = 0) ∨ ∃ page, Received pages page ∧ page.position = read ∧
      state.log.next page.log loaded.name loaded.app page.expired = loaded.next state.log events := by
  obtain ⟨_, _, h | ⟨_, page, after, received_, position, rfl, h⟩⟩ := reads.seen consistent only keep
  · exact .inl h
  refine .inr ⟨page, received_, position, ?_⟩
  unfold Loaded.next Log.next
  have : ∀ log : Log, (∀ event ∈ log, event ∈ page.log) → log.findSome? (fun (event, position) => loaded.app.handles.findSome? fun type =>
      if (received loaded.name type).isPrefixOf event.key ∧ (state.log.handled loaded.name type).any (· < position) ∧
        (position ∈ page.expired → state.log.isCurrent event position) then some (type, event, position) else none) =
      (log.filter fun event => after < event.2 ∧ keeps event.1.key).findSome? (fun (event, position) => loaded.app.handles.findSome? fun type =>
      if (received loaded.name type).isPrefixOf event.key ∧ (state.log.handled loaded.name type).any (· < position) ∧
        (position ∈ [] → state.log.isCurrent event position) then some (type, event, position) else none) := by
    intro log
    induction log with
    | nil => intro _; rfl
    | cons event log ih =>
      intro inside
      have ih := ih fun event member => inside event (List.mem_cons_of_mem _ member)
      have member := inside event (List.mem_cons_self ..)
      have there : event.2 ∉ page.expired := fun expired => (Page.mem_expired.1 expired).2 (List.mem_map.2 ⟨event, member, rfl⟩)
      by_cases kept : after < event.2 ∧ keeps event.1.key
      · rw [List.filter_cons_of_pos (by simpa using kept), List.findSome?_cons, List.findSome?_cons, ih]
        simp only [there, List.not_mem_nil]
      · rw [List.filter_cons_of_neg (by simpa using kept), List.findSome?_cons, ih]
        obtain ⟨event, position⟩ := event
        have none : loaded.app.handles.findSome? (fun type => if (received loaded.name type).isPrefixOf event.key ∧
            (state.log.handled loaded.name type).any (· < position) ∧ (position ∈ page.expired → state.log.isCurrent event position)
            then some (type, event, position) else Option.none) = Option.none := by
          refine List.findSome?_eq_none_iff.2 fun type handles => ite_eq_right ?_
          rintro ⟨isPrefix, unhandled, _⟩
          have isPrefix := List.isPrefixOf_iff_prefix.1 isPrefix
          obtain ⟨handled, found, less⟩ := (Option.any_eq_true _ _).1 unhandled
          have : ¬ after < position := fun late => kept ⟨late, keep type handles _ isPrefix⟩
          have := h _ member (Nat.le_of_not_lt this) type handles isPrefix handled found isCurrent.1
          simp at less this; omega
        simp only [none]
  exact this page.log fun _ member => member

/-- What the batch of a call contains: the position of the event and what the component has published, or only why it has failed. -/
def Loaded.publishes (loaded : Loaded) (type : Key) (position : Nat) : Except String (List Event) → List Event
  | .ok published => ⟨["handled", loaded.name] ++ type, some (.position position)⟩ :: published
  | .error reason => [⟨["failed", loaded.name] ++ type, some (.data reason)⟩]

/-- The batch of a call, as the documentation of `Next::Call` describes it. The component receives an event, reads `value` from
pages of current events, and publishes only what the app may. -/
structure Loaded.Calls (loaded : Loaded) (code : String → Component) (pages : Page → Prop) (state : Page) (type : Key) (event : Event)
    (position : Nat) (batch : Batch) (value : Key → Option Value) : Prop where
  after : batch.after = state.position
  last : state.position ≤ batch.last
  states : loaded.states ⊆ batch.reads
  fromPages : ∀ key, batch.hasRead key → ∃ other, pages other ∧ batch.Uses other ∧ value key = other.log.value key
  /-- `reads` names everything that the component has read. -/
  reads : ∀ value', (∀ key, batch.hasRead key → value' key = value key) →
    code loaded.app.component (.event position event) value' = code loaded.app.component (.event position event) value
  may : ∀ published, code loaded.app.component (.event position event) value = .ok published → ∀ event ∈ published, loaded.app.may event.key
  events : batch.events = loaded.publishes type position (code loaded.app.component (.event position event) value)

/-- The batch of a call is one of the protocol, so it publishes what the specification says. `next` is what the host has read. -/
theorem Reads.computed (consistent : Consistent code pages) (only : ∀ page events read after, pages page → waits page.log events read after → loaded.Waits page.log events read after)
    (keep : ∀ type ∈ loaded.app.handles, ∀ key, received loaded.name type <+: key → keeps key)
    (reads : Reads pages keeps waits state events read) (isCurrent : loaded.IsCurrent state.log) (from_ : loaded.From pages)
    {type : Key} {event : Event} {position : Nat} (first : loaded.next state.log events = some (type, event, position)) :
    ∃ next : Page, Received pages next ∧ next.position = read ∧ ∀ (batch : Batch) (value : Key → Option Value),
      batch.transaction = .call loaded.name none next.expired → loaded.Calls code pages state type event position batch value →
      batch.Computed code pages state next value := by
  obtain ⟨rfl, _⟩ | ⟨next, received_, same, equal⟩ := reads.next consistent only keep isCurrent
  · cases first
  have ⟨known, current, _⟩ := reads.seen consistent only keep
  -- The current configuration is the one that the host has loaded.
  have found : state.log.configuration.apps.lookup loaded.name = some loaded.app := by
    obtain ⟨⟨value, place⟩, now, same⟩ := Option.map_eq_some_iff.1 isCurrent.1
    have ⟨sorted, only⟩ := from_.only consistent known
    obtain ⟨c, equal, found⟩ := only _ ((current_eq_some sorted).1 now).1 same
    cases equal
    unfold Log.configuration Log.value
    rw [now]; exact found
  have ⟨_, handles, _⟩ := next_eq_some first
  refine ⟨next, received_, same, fun batch value transaction ⟨after, last, states_, pages_, determined, may, events_⟩ => ?_⟩
  -- With the same values, the transaction publishes the same.
  have run : ∀ value', (∀ key, batch.hasRead key → value' key = value key) →
      batch.events = batch.transaction.run (fun name input _ => code name input value') state.log next.log := by
    intro value' same
    rw [events_, transaction]
    simp only [Transaction.run, found, equal, first, Option.bind_eq_bind, Option.bind_some, determined value' same]
    have none : (loaded.app.handles.all fun type => state.log.value (["failed", loaded.name] ++ type) = none) = true := by
      simpa using isCurrent.2
    cases outcome : code loaded.app.component (.event position event) value with
    | ok published =>
      have : (published.all (loaded.app.may ·.key)) = true := List.all_eq_true.2 (may published outcome)
      simp only [Loaded.publishes, none, this, guard, ite_true]; rfl
    | error reason => simp only [Loaded.publishes, none, isCurrent.2 type handles, guard, ite_true]; rfl
  refine ⟨⟨known, current, by omega, last⟩, ⟨received_, fun name expired same => ?_⟩, pages_, run value fun _ _ => rfl, run, ?_, fun empty => ?_⟩
  · rw [transaction] at same; cases same; rfl
  · rw [transaction]
    simp only [states, found, Option.elim_some]
    exact states_
  · rw [events_] at empty; unfold Loaded.publishes at empty; split at empty <;> simp at empty

end Locket.Protocol
