import Locket.Spec

/-!
# Consequences of the specification

Properties of every valid history that a reader expects, and that `Spec` does not state.
-/

namespace Locket

variable {code : String → Component} {log : Log} {history before after : History} {entry : Entry}

/-! ## The last transaction -/

@[elab_as_elim]
theorem append_induction {α} {motive : List α → Prop} (nil : motive [])
    (append : ∀ list last, motive list → motive (list ++ [last])) (list : List α) : motive list := by
  rw [← list.reverse_reverse]
  induction list.reverse with
  | nil => exact nil
  | cons last list ih => rw [List.reverse_cons]; exact append _ _ ih

theorem valid_append : Valid code (history ++ [entry]) ↔ Valid code history ∧
    entry.events = entry.transaction.run code history.log ∧ ∀ event ∈ history.log, event.2 < entry.position := by
  constructor
  · intro h
    refine ⟨fun i less => ?_, by have := h history.length (by simp); rwa [List.getElem_concat_length rfl, List.take_left'  rfl] at this⟩
    have := h i (by simp; omega)
    rwa [List.getElem_append_left less, List.take_append_of_le_length (by omega)] at this
  · rintro ⟨h, last⟩ i less
    simp at less
    rcases Nat.lt_or_eq_of_le (Nat.le_of_lt_succ less) with less | rfl
    · rw [List.getElem_append_left less, List.take_append_of_le_length (by omega)]; exact h i less
    · rw [List.getElem_concat_length rfl, List.take_left' rfl]; exact last

/-- Every beginning of a valid history is valid. -/
theorem valid_prefix : Valid code (before ++ after) → Valid code before := by
  induction after using append_induction with
  | nil => simp
  | append after last ih => rw [← List.append_assoc, valid_append]; exact fun h => ih h.1

/-- A property holds of every valid history if it holds of the empty one and every transaction preserves it. -/
@[elab_as_elim]
theorem valid_induction {motive : History → Prop} (nil : motive [])
    (append : ∀ (history : History) position transaction, Valid code history → (∀ event ∈ history.log, event.2 < position) → motive history →
      motive (history ++ [⟨position, transaction, transaction.run code history.log⟩]))
    {history : History} (valid : Valid code history) : motive history := by
  revert valid
  induction history using append_induction with
  | nil => exact fun _ => nil
  | append history entry ih =>
    obtain ⟨position, transaction, events⟩ := entry
    rw [valid_append]
    rintro ⟨valid, equal, last⟩
    cases (show events = transaction.run code (History.log history) from equal)
    exact append history position transaction valid last (ih valid)

/-! ## Events and current values after a transaction -/

theorem events_append : History.log (history ++ [entry]) = history.log ++ entry.events.zipIdx entry.position := by
  simp [History.log]

/-- The positions of the events increase. -/
def Log.Sorted (log : Log) : Prop := log.Pairwise (·.2 < ·.2)

theorem sorted_zipIdx (events : List Event) (position : Nat) : (events.zipIdx position).Pairwise (·.2 < ·.2) := by
  have := List.pairwise_lt_range' (s := position) (n := events.length) (step := 1)
  rwa [← List.zipIdx_map_snd position events, List.pairwise_map] at this

theorem sorted (valid : Valid code history) : history.log.Sorted := by
  refine valid_induction .nil (fun history position transaction _ last ih => ?_) valid
  rw [Log.Sorted, events_append, List.pairwise_append]
  exact ⟨ih, sorted_zipIdx .., fun a ha b hb => Nat.lt_of_lt_of_le (last a ha) (List.mem_zipIdx hb).1⟩

/-- A position names one event. -/
theorem position_unique (sorted : log.Sorted) {a b : Event} {position : Nat} (ha : (a, position) ∈ log)
    (hb : (b, position) ∈ log) : a = b := by
  obtain ⟨earlier, later, split⟩ := List.append_of_mem ha
  rw [Log.Sorted, split] at sorted
  rw [split] at hb
  simp [List.pairwise_append] at sorted hb
  grind

/-- The current value of a key is that of its last event. -/
theorem current_eq_some (sorted : log.Sorted) {key : Key} {value : Value} {position : Nat} : log.current key = some (value, position) ↔
    (⟨key, some value⟩, position) ∈ log ∧
      ∀ event later, (event, later) ∈ log → event.key = key → later ≤ position := by
  unfold Log.Sorted at sorted
  unfold Log.current
  rw [List.findRev?_eq_find?_reverse]
  constructor
  · intro h
    obtain ⟨⟨event, _⟩, found, h⟩ := Option.bind_eq_some_iff.1 h
    obtain ⟨_, held, e⟩ := Option.map_eq_some_iff.1 h
    cases e
    obtain ⟨same, later, earlier, split, none⟩ := List.find?_eq_some_iff_append.1 found
    have split := congrArg List.reverse split
    simp at split same none
    subst same
    obtain ⟨_, _⟩ := event
    cases (show _ = some value from held)
    rw [split] at sorted ⊢
    simp [List.pairwise_append] at sorted ⊢
    grind
  · rintro ⟨member, last⟩
    obtain ⟨earlier, later, split⟩ := List.append_of_mem member
    rw [split] at sorted last ⊢
    have : (earlier ++ (⟨key, some value⟩, position) :: later).reverse.find? (·.1.key = key) =
        some (⟨key, some value⟩, position) := by
      rw [List.find?_eq_some_iff_append]
      refine ⟨by simp, later.reverse, earlier.reverse, by simp, ?_⟩
      simp [List.pairwise_append] at sorted last ⊢
      grind
    rw [this]; rfl

/-- A transaction changes only the keys that it publishes. -/
theorem current_append {key : Key} (other : ∀ event ∈ entry.events, event.key ≠ key) :
    Log.current (History.log (history ++ [entry])) key = history.log.current key := by
  have : (entry.events.zipIdx entry.position).findRev? (·.1.key = key) = none := by
    rw [List.findRev?_eq_find?_reverse, List.find?_eq_none]
    rintro ⟨event, position⟩ member
    simpa using other event (List.fst_mem_of_mem_zipIdx (List.mem_reverse.1 member))
  unfold Log.current
  rw [events_append, List.findRev?_eq_find?_reverse, List.reverse_append, List.find?_append,
    ← List.findRev?_eq_find?_reverse, this, List.findRev?_eq_find?_reverse]
  rfl

/-! ## What a transaction publishes -/

theorem guard_eq_some {p : Prop} [Decidable p] {u : Unit} : (guard p : Option Unit) = some u ↔ p := by
  by_cases p <;> simp_all [guard, failure]

theorem mem_getD {α} {x : α} {list : Option (List α)} : x ∈ list.getD [] ↔ ∃ l, list = some l ∧ x ∈ l := by
  cases list <;> simp

theorem begin_published {c : Configuration} {event : Event} (member : event ∈ c.begin log) :
    (∃ rest, event = ⟨"handled" :: rest, some .start⟩ ∧ log.value event.key = none) ∨
      (event.value = none ∧ event.key.head? ∈ ["handled", "failed", "request", "command"].map some) := by
  simp only [Configuration.begin, List.mem_append, List.mem_map, List.mem_filter, List.mem_eraseDups,
    List.mem_flatMap] at member
  rcases member with ⟨key, ⟨⟨app, _, type, _, rfl⟩, h⟩, rfl⟩ | ⟨key, h, rfl⟩
  · exact .inl ⟨_, rfl, by simpa using h⟩
  · exact .inr ⟨rfl, by simp at h ⊢; grind⟩

/-- A call publishes what its app may publish, after its progress if it handles an event, or it fails. -/
theorem called {name : String} {request : Option String} {expired : List Nat} :
    (∃ app type input position events, log.next log name app expired = some (type, input, position) ∧ (∀ event ∈ events, app.may event.key) ∧
      Transaction.run code log (.call name request expired) = ⟨["handled", name] ++ type, some (.position position)⟩ :: events) ∨
    (∃ app : App, ∀ event ∈ Transaction.run code log (.call name request expired), app.may event.key) ∨
    (∀ event ∈ Transaction.run code log (.call name request expired), ∃ type reason,
      event = ⟨["failed", name] ++ type, some (.data reason)⟩) := by
  cases h : Transaction.run code log (.call name request expired) with
  | nil => exact .inr (.inr (by simp))
  | cons first rest =>
    have member : first ∈ Transaction.run code log (.call name request expired) := by simp [h]
    rw [← h]
    simp only [Transaction.run, mem_getD] at member ⊢
    obtain ⟨events, result, member⟩ := member
    rw [result, Option.getD_some]
    simp [Option.bind_eq_some_iff] at result
    obtain ⟨app, _, result⟩ := result
    cases request with
    | some request =>
      simp at result
      split at result
      · simp [Option.bind_eq_some_iff, guard_eq_some] at result
        obtain ⟨allowed, rfl⟩ := result
        exact .inr (.inl ⟨app, by simpa using allowed⟩)
      · cases result
        exact .inr (.inr fun event member => by split at member <;> simp_all)
    | none =>
      simp [Option.bind_eq_some_iff] at result
      obtain ⟨_, type, input, position, next, result⟩ := result
      split at result
      · simp [Option.bind_eq_some_iff, guard_eq_some] at result
        obtain ⟨allowed, rfl⟩ := result
        exact .inl ⟨app, type, input, position, _, next, allowed, rfl⟩
      · cases result
        exact .inr (.inr fun event member => ⟨type, by split at member <;> simp_all⟩)

theorem published {transaction : Transaction} {event : Event} (member : event ∈ transaction.run code log) :
    match transaction with
    | .deploy c => c.number = log.configuration.number + 1 ∧
        (event = ⟨["configuration"], some (.configuration c)⟩ ∨ event ∈ c.begin log)
    | .observe host _ => ∃ type ∈ observed, [type, host] <+: event.key
    | .answer position _ => ∃ request, (request, position) ∈ log ∧
        (log.current request.key).map (·.2) = some position ∧ request.key.head? ∈ [some "request", some "command"] ∧
        (event.key.head? ∈ [some "answer", some "command-answer"] ∨ event = ⟨request.key, none⟩)
    | .call name _ expired => (∃ app : App, app.may event.key) ∨ (∃ type reason, event = ⟨["failed", name] ++ type, some (.data reason)⟩) ∨
        ∃ app type input position, log.next log name app expired = some (type, input, position) ∧
          event = ⟨["handled", name] ++ type, some (.position position)⟩ := by
  cases transaction with
  | deploy c => simp only [Transaction.run] at member; split at member <;> simp_all
  | observe host events =>
    simp only [Transaction.run] at member
    split at member
    · rename_i h; simp at h; exact h event member
    · simp at member
  | answer position response =>
    simp only [Transaction.run, mem_getD] at member
    simp [Option.bind_eq_some_iff] at member
    obtain ⟨_, ⟨request, _, found, ⟨_, current⟩, type, head, _, lookup, rfl⟩, member⟩ := member
    have := List.mem_of_find?_eq_some found
    have same := List.find?_some found
    simp at same
    subst same
    refine ⟨request, this, by simpa [Log.isCurrent] using guard_eq_some.1 current, ?_⟩
    simp [List.lookup] at lookup member ⊢
    grind
  | call name request expired =>
    rcases called (code := code) (log := log) (name := name) (request := request) (expired := expired) with
      ⟨app, type, input, position, events, next, allowed, run⟩ | ⟨app, allowed⟩ | failed
    · rw [run, List.mem_cons] at member
      rcases member with rfl | member
      · exact .inr (.inr ⟨app, type, input, position, next, rfl⟩)
      · exact .inl ⟨app, allowed event member⟩
    · exact .inl ⟨app, allowed event member⟩
    · exact .inr (.inl (failed event member))

/-! ## Configurations -/

/-- The numbers of the configurations in the order of the log. -/
def Log.numbers (log : Log) : List Nat := log.filterMap fun (event, _) =>
  match event with | ⟨["configuration"], some (.configuration c)⟩ => some c.number | _ => none

theorem begin_other {c : Configuration} {event : Event} (member : event ∈ c.begin log) : event.key ≠ ["configuration"] := by
  rcases begin_published member with ⟨_, rfl, _⟩ | ⟨_, h⟩ <;> intro same <;> simp_all

/-- Only a deployment publishes `configuration`. -/
theorem only_deploy {transaction : Transaction} {event : Event} (member : event ∈ transaction.run code log)
    (key : event.key = ["configuration"]) : ∃ c, transaction = .deploy c := by
  have h := published member
  cases transaction with
  | deploy c => exact ⟨c, rfl⟩
  | observe => obtain ⟨_, _, _, h⟩ := h; simp [key] at h
  | answer => obtain ⟨_, _, _, head, h | rfl⟩ := h <;> simp_all
  | call => rcases h with ⟨_, h⟩ | ⟨_, _, rfl⟩ | ⟨_, _, _, _, _, rfl⟩ <;> simp_all [App.may, reserved]

theorem numbers_other {entry : Entry} (other : ∀ event ∈ entry.events, event.key ≠ ["configuration"]) :
    Log.numbers (History.log (history ++ [entry])) = history.log.numbers := by
  rw [Log.numbers, events_append, List.filterMap_append]
  suffices h : (entry.events.zipIdx entry.position).filterMap _ = [] by rw [h, List.append_nil]; rfl
  rw [List.filterMap_eq_nil_iff]
  rintro ⟨event, position⟩ member
  have := other event (List.fst_mem_of_mem_zipIdx member)
  grind

theorem configuration_other {entry : Entry} (other : ∀ event ∈ entry.events, event.key ≠ ["configuration"]) :
    Log.configuration (History.log (history ++ [entry])) = history.log.configuration := by
  simp [Log.configuration, Log.value, current_append other]

/-- The configurations have the numbers 1, 2, 3 and so on, and the current one has the last number. -/
theorem numbered (valid : Valid code history) : history.log.numbers = List.range' 1 history.log.configuration.number := by
  refine valid_induction rfl ?_ valid
  intro history position transaction valid last ih
  by_cases deploys : ∃ event ∈ transaction.run code history.log, event.key = ["configuration"]
  · obtain ⟨event, member, key⟩ := deploys
    obtain ⟨c, rfl⟩ := only_deploy member key
    have number := (published member).1
    have run : Transaction.run code history.log (.deploy c) = ⟨["configuration"], some (.configuration c)⟩ :: c.begin history.log := by
      simp only [Transaction.run] at member ⊢
      split at member <;> simp_all
    rw [run]
    have configuration : Log.configuration (History.log (history ++ [⟨position, .deploy c, ⟨["configuration"], some (.configuration c)⟩ :: c.begin history.log⟩])) = c := by
      have : Log.current (History.log (history ++ [⟨position, .deploy c, ⟨["configuration"], some (.configuration c)⟩ :: c.begin history.log⟩])) ["configuration"] =
          some (.configuration c, position) := by
        rw [current_eq_some (run ▸ sorted (valid_append.2 ⟨valid, rfl, last⟩)), events_append]
        refine ⟨by simp, ?_⟩
        intro event later member key
        rcases List.mem_append.1 member with member | member
        · exact Nat.le_of_lt (last _ member)
        · rw [List.zipIdx_cons, List.mem_cons] at member
          rcases member with h | member
          · cases h; exact Nat.le_refl _
          · exact absurd key (begin_other (List.fst_mem_of_mem_zipIdx member))
      simp [Log.configuration, Log.value, this]
    rw [configuration, number, List.range'_1_concat, ← ih, Log.numbers, events_append, List.filterMap_append,
      List.zipIdx_cons, List.filterMap_cons]
    have : ((c.begin history.log).zipIdx (position + 1)).filterMap (fun (event, _) =>
        match event with | ⟨["configuration"], some (.configuration c)⟩ => some c.number | _ => none) = [] := by
      rw [List.filterMap_eq_nil_iff]
      rintro ⟨event, position⟩ member
      have := begin_other (List.fst_mem_of_mem_zipIdx member)
      grind
    rw [this]
    simp [number, Log.numbers, Nat.add_comm]
  · have other : ∀ event ∈ transaction.run code history.log, event.key ≠ ["configuration"] := by
      intro event member key; exact deploys ⟨event, member, key⟩
    rw [numbers_other other, configuration_other other]; exact ih

/-! ## Answers -/

/-- Whether a later event has the key of the event at a position. -/
def Log.ended (log : Log) (position : Nat) : Prop :=
  ∃ event other later, (event, position) ∈ log ∧ (other, later) ∈ log ∧ other.key = event.key ∧ position < later

theorem ended_append {position : Nat} : history.log.ended position → Log.ended (History.log (history ++ [entry])) position := by
  rintro ⟨event, other, later, member, member', rest⟩
  rw [Log.ended, events_append]
  exact ⟨event, other, later, List.mem_append_left _ member, List.mem_append_left _ member', rest⟩

theorem answered_ends {position next : Nat} {response : String} (valid : Valid code history) (last : ∀ event ∈ history.log, event.2 < next)
    (answered : Transaction.run code history.log (.answer position response) ≠ []) : ¬ history.log.ended position ∧
      Log.ended (History.log (history ++ [⟨next, .answer position response, Transaction.run code history.log (.answer position response)⟩])) position := by
  have sorted := sorted valid
  obtain ⟨event, member⟩ := List.exists_mem_of_ne_nil _ answered
  obtain ⟨request, found, current, _, _⟩ := published member
  obtain ⟨⟨value, place⟩, held, same⟩ := Option.map_eq_some_iff.1 current
  rw [show place = position from same] at held
  constructor
  · rintro ⟨event, other, later, member, member', same, less⟩
    cases position_unique sorted member found
    exact absurd (((current_eq_some sorted).1 held).2 other later member' same) (Nat.not_le.2 less)
  · have removed : ⟨request.key, none⟩ ∈ Transaction.run code history.log (.answer position response) := by
      simp only [Transaction.run, mem_getD] at member ⊢
      simp [Option.bind_eq_some_iff] at member ⊢
      obtain ⟨_, ⟨request', _, found', guarded, type, head, _, lookup, rfl⟩, _⟩ := member
      have same := List.find?_some found'
      simp at same
      subst same
      cases position_unique sorted found (List.mem_of_find?_eq_some found')
      exact ⟨_, ⟨request, _, found', guarded, type, head, _, lookup, rfl⟩, by simp⟩
    obtain ⟨index, less, equal⟩ := List.mem_iff_getElem.1 removed
    refine ⟨request, ⟨request.key, none⟩, next + index, ?_, ?_, rfl, Nat.lt_add_right _ (last _ found)⟩ <;>
      rw [events_append, List.mem_append]
    · exact .inl found
    · exact .inr (List.mem_iff_getElem.2 ⟨index, by simpa using less, by simp [equal]⟩)

/-- A request stays current until it is answered, an app publishes its key again, or no app of a new configuration may publish it. -/
theorem request_kept {request : Event} {position : Nat} (valid : Valid code (history ++ [entry]))
    (current : (history.log.current request.key).map (·.2) = some position) (head : request.key.head? ∈ [some "request", some "command"]) :
    ((History.log (history ++ [entry])).current request.key).map (·.2) = some position ∨ (∃ response, entry.transaction = .answer position response) ∨
      (∃ c, entry.transaction = .deploy c ∧ ¬ c.apps.any (·.2.may request.key)) ∨
      (∃ name input expired, entry.transaction = .call name input expired) ∧ ∃ event ∈ entry.events, event.key = request.key := by
  by_cases other : ∀ event ∈ entry.events, event.key ≠ request.key
  · exact .inl (by rw [current_append other]; exact current)
  · obtain ⟨event, member, same⟩ : ∃ event ∈ entry.events, event.key = request.key := by simpa using other
    have run := member
    rw [(valid_append.1 valid).2.1] at run
    rw [← same] at head current ⊢
    simp only [List.mem_cons, List.not_mem_nil, or_false] at head
    refine .inr ?_
    cases transaction : entry.transaction with
    | deploy c =>
      rw [transaction] at run
      have facts := published run
      refine .inr (.inl ⟨c, rfl, ?_⟩)
      rcases facts.2 with rfl | begun
      · simp at head
      · simp only [Configuration.begin, List.mem_append, List.mem_map, List.mem_filter, List.mem_eraseDups, List.mem_flatMap] at begun
        rcases begun with ⟨key, ⟨⟨app, _, type, _, rfl⟩, _⟩, rfl⟩ | ⟨old, ⟨_, h⟩, rfl⟩
        · simp at head
        · simp at h ⊢; exact h.2.2.2
    | observe host states =>
      rw [transaction] at run
      have facts := published run
      obtain ⟨type, observed, isPrefix⟩ := facts
      obtain ⟨rest, equal⟩ := isPrefix
      rw [← equal] at head
      simp [Locket.observed] at observed head
      rcases observed with rfl | rfl | rfl <;> simp at head
    | answer place response =>
      rw [transaction] at run
      have facts := published run
      obtain ⟨request', _, current', _, isAnswer | rfl⟩ := facts
      · simp only [List.mem_cons, List.not_mem_nil, or_false] at isAnswer
        rcases head with head | head <;> rw [head] at isAnswer <;> simp at isAnswer
      · rw [show (history.log.current request'.key).map (·.2) = some place from current'] at current
        cases current; exact .inl ⟨response, rfl⟩
    | call name input expired => exact .inr (.inr ⟨⟨name, input, expired, rfl⟩, event, member, rfl⟩)

/-- A request is answered at most once, whoever has performed it and however often. -/
theorem answered_once {position place : Nat} {first second : String} {answer : List Event} (answered : answer ≠ [])
    (valid : Valid code (before ++ [⟨place, .answer position first, answer⟩] ++ after ++ [entry]))
    (again : entry.transaction = .answer position second) : entry.events = [] := by
  have ⟨earlier, equal, last⟩ := valid_append.1 valid
  have ⟨valid', start, last'⟩ := valid_append.1 (valid_prefix earlier)
  simp only at start last'
  subst start
  have : Log.ended (History.log (before ++ [⟨place, .answer position first, Transaction.run code before.log (.answer position first)⟩] ++ after))
      position := by
    clear valid earlier equal last
    induction after using append_induction with
    | nil => rw [List.append_nil]; exact (answered_ends valid' last' answered).2
    | append after last ih => rw [← List.append_assoc]; exact ended_append ih
  rw [equal, again]
  apply Classical.byContradiction
  intro nonempty
  exact (answered_ends earlier last nonempty).1 this

/-! ## Handled events -/

theorem nodup_eraseDups {α} [BEq α] [LawfulBEq α] : ∀ list : List α, list.eraseDups.Nodup
  | [] => by simp
  | a :: list => by
    rw [List.eraseDups_cons, List.nodup_cons]
    exact ⟨by simp, nodup_eraseDups _⟩
termination_by list => list.length
decreasing_by simp; exact Nat.lt_succ_of_le (List.length_filter_le ..)

/-- No transaction publishes the progress of an app twice. -/
theorem handled_distinct (transaction : Transaction) : (transaction.run code log).Pairwise fun a b =>
    ∀ id, a.key = "handled" :: id → b.key = "handled" :: id → a.value = none ∨ b.value = none := by
  have none_handled {events : List Event} (h : ∀ event ∈ events, event.key.head? ≠ some "handled") : events.Pairwise fun a b =>
      ∀ id, a.key = "handled" :: id → b.key = "handled" :: id → a.value = none ∨ b.value = none := by
    refine List.Pairwise.imp_of_mem (R := fun _ _ => True) ?_ (List.pairwise_of_forall fun _ _ => trivial)
    intro a b ha _ _ id key; exact absurd (by simp [key]) (h a ha)
  cases transaction with
  | deploy c =>
    simp only [Transaction.run]
    split
    · refine List.pairwise_cons.2 ⟨by simp, ?_⟩
      simp only [Configuration.begin, List.pairwise_append, List.pairwise_map]
      refine ⟨?_, List.pairwise_of_forall fun _ _ => by simp, ?_⟩
      · refine List.Pairwise.imp ?_ (List.Pairwise.filter _ (List.nodup_iff_pairwise_ne.1 (nodup_eraseDups _)))
        intro a b different id ha hb; exact absurd (ha.trans hb.symm) different
      · intro _ _ b hb _ _ _
        obtain ⟨_, _, rfl⟩ := List.mem_map.1 hb; exact .inr rfl
    · exact .nil
  | observe | answer =>
    refine none_handled fun event member head => ?_
    have h := published member
    simp only at h
    first
    | obtain ⟨_, member, _, h⟩ := h; simp [← h, observed] at head member; simp_all
    | obtain ⟨_, _, _, h, h' | rfl⟩ := h <;> simp_all
  | call name request expired =>
    rcases called (code := code) (log := log) (name := name) (request := request) (expired := expired) with
      ⟨app, type, input, position, events, _, allowed, run⟩ | ⟨app, allowed⟩ | failed
    · rw [run]
      have other : ∀ event ∈ events, event.key.head? ≠ some "handled" := by
        intro event member; have := allowed event member; simp [App.may, reserved] at this; exact this.2.2.1
      exact List.pairwise_cons.2 ⟨fun b hb id _ key => absurd (by simp [key]) (other b hb), none_handled other⟩
    · exact none_handled fun event member => by have := allowed event member; simp [App.may, reserved] at this; exact this.2.2.1
    · exact none_handled fun event member => by obtain ⟨_, _, rfl⟩ := failed event member; simp

theorem handled_eq_some {name : String} {type : Key} {handled : Nat} (h : log.handled name type = some handled) :
    (∃ place, log.current (["handled", name] ++ type) = some (.position handled, place)) ∨
      log.current (["handled", name] ++ type) = some (.start, handled) := by
  unfold Log.handled at h
  split at h <;> simp_all

theorem next_eq_some {events : Log} {expired : List Nat} {name : String} {app : App} {type : Key} {event : Event} {position : Nat}
    (h : log.next events name app expired = some (type, event, position)) : (event, position) ∈ events ∧ type ∈ app.handles ∧
      ∃ handled, log.handled name type = some handled ∧ handled < position := by
  obtain ⟨⟨event, place⟩, found, h⟩ := List.exists_of_findSome?_eq_some h
  obtain ⟨type', handles, h⟩ := List.exists_of_findSome?_eq_some h
  split at h
  · rename_i less
    cases h
    obtain ⟨handled, h, less⟩ := Option.any_eq_true _ _ |>.1 less.2.1
    exact ⟨found, handles, handled, h, by simpa using less⟩
  · cases h

/-- An app handles each event at most once, in the order of the log: the positions that it publishes increase. -/
theorem handled_increases (valid : Valid code history) {id : Key} {p₁ p₂ q₁ q₂ : Nat}
    (first : (⟨"handled" :: id, some (.position p₁)⟩, q₁) ∈ history.log)
    (second : (⟨"handled" :: id, some (.position p₂)⟩, q₂) ∈ history.log) (order : q₁ < q₂) : p₁ < p₂ := by
  suffices h : (∀ p q, (⟨"handled" :: id, some (.position p)⟩, q) ∈ history.log → p ≤ q) ∧
      ∀ p₁ p₂ q₁ q₂, (⟨"handled" :: id, some (.position p₁)⟩, q₁) ∈ history.log →
        (⟨"handled" :: id, some (.position p₂)⟩, q₂) ∈ history.log → q₁ < q₂ → p₁ < p₂ from h.2 _ _ _ _ first second order
  clear first second order
  refine valid_induction ?_ ?_ valid
  · exact ⟨fun _ _ h => absurd h List.not_mem_nil, fun _ _ _ _ h => absurd h List.not_mem_nil⟩
  intro history position transaction valid last ⟨bounded, increases⟩
  have sorted := sorted valid
  -- What a new event says about the old ones.
  have new : ∀ p, ⟨"handled" :: id, some (.position p)⟩ ∈ transaction.run code history.log → p < position ∧
      ∀ p₁ q₁, (⟨"handled" :: id, some (.position p₁)⟩, q₁) ∈ history.log → p₁ < p := by
    intro p member
    have h := published member
    cases transaction with
    | deploy c =>
      rcases h.2 with h | h
      · cases h
      · rcases begin_published h with ⟨_, h, _⟩ | ⟨h, _⟩ <;> cases h
    | observe => obtain ⟨type, h, _, same⟩ := h; cases (List.cons.inj same).1; simp [observed] at h
    | answer => obtain ⟨_, _, _, _, h | h⟩ := h <;> simp at h
    | call name request =>
      rcases h with ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨app, type, input, place, next, h⟩
      · simp [App.may, reserved] at h
      · simp at h
      · cases h
        obtain ⟨found, _, handled, h, less⟩ := next_eq_some next
        refine ⟨last _ found, fun p₁ q₁ old => Nat.lt_of_le_of_lt ?_ less⟩
        rcases handled_eq_some h with ⟨place, current⟩ | current <;>
          have ⟨current, latest⟩ := (current_eq_some sorted).1 current
        · rcases Nat.lt_or_eq_of_le (latest _ _ old rfl) with less | rfl
          · exact Nat.le_of_lt (increases _ _ _ _ old current less)
          · cases position_unique sorted old current; exact Nat.le_refl _
        · exact Nat.le_trans (bounded _ _ old) (latest _ _ old rfl)
  constructor
  · intro p q member
    rw [events_append, List.mem_append] at member
    rcases member with member | member
    · exact bounded _ _ member
    · have := new p (List.fst_mem_of_mem_zipIdx member); have := (List.mem_zipIdx member).1; simp only at this; omega
  · intro p₁ p₂ q₁ q₂ first second order
    rw [events_append, List.mem_append] at first second
    rcases first with first | first <;> rcases second with second | second
    · exact increases _ _ _ _ first second order
    · exact (new p₂ (List.fst_mem_of_mem_zipIdx second)).2 _ _ first
    · have := last _ second; have := (List.mem_zipIdx first).1; simp only at this; omega
    · have distinct := handled_distinct (code := code) (log := history.log) transaction
      rw [List.pairwise_iff_getElem] at distinct
      simp only at first second
      obtain ⟨_, _, a⟩ := List.mem_zipIdx first
      obtain ⟨_, _, b⟩ := List.mem_zipIdx second
      have := distinct (q₁ - position) (q₂ - position) (by omega) (by omega) (by omega) id (by simp [← a]) (by simp [← b])
      simp [← a, ← b] at this

end Locket
