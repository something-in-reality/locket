import Locket.Spec

/-!
# Consequences of the specification

Properties of every valid log that a reader expects, and that `Spec` does not state.
-/

namespace Locket

variable {code : String → Component} {log before after : Log} {entry : Entry}

/-! ## The last transaction -/

@[elab_as_elim]
theorem append_induction {α} {motive : List α → Prop} (nil : motive [])
    (append : ∀ list last, motive list → motive (list ++ [last])) (list : List α) : motive list := by
  rw [← list.reverse_reverse]
  induction list.reverse with
  | nil => exact nil
  | cons last list ih => rw [List.reverse_cons]; exact append _ _ ih

theorem run_append (transactions : List Transaction) (last : Transaction) :
    run code (transactions ++ [last]) = run code transactions ++ [⟨last, last.run code (run code transactions)⟩] := by
  simp [run]

theorem valid_append : Valid code (log ++ [entry]) ↔ Valid code log ∧ entry.events = entry.transaction.run code log := by
  unfold Valid
  rw [List.map_append, List.map_singleton, run_append]
  constructor
  · intro h
    obtain ⟨h₁, h₂⟩ := List.append_inj' h rfl
    refine ⟨h₁, ?_⟩
    rw [← h₁] at h₂
    exact congrArg (·.events) (List.singleton_inj.1 h₂)
  · rintro ⟨h₁, h₂⟩
    rw [← h₁, ← h₂]

/-- Every beginning of a valid log is valid. -/
theorem valid_prefix : Valid code (before ++ after) → Valid code before := by
  induction after using append_induction with
  | nil => simp
  | append after last ih => rw [← List.append_assoc, valid_append]; exact fun h => ih h.1

/-- A property holds of every valid log if it holds of the empty one and every transaction preserves it. -/
@[elab_as_elim]
theorem valid_induction {motive : Log → Prop} (nil : motive [])
    (append : ∀ log transaction, Valid code log → motive log → motive (log ++ [⟨transaction, transaction.run code log⟩]))
    {log : Log} (valid : Valid code log) : motive log := by
  revert valid
  induction log using append_induction with
  | nil => exact fun _ => nil
  | append log entry ih =>
    obtain ⟨transaction, events⟩ := entry
    rw [valid_append]
    rintro ⟨valid, equal⟩
    cases (show events = transaction.run code log from equal)
    exact append log transaction valid (ih valid)

/-! ## Events and current values after a transaction -/

theorem events_append : Log.events (log ++ [entry]) = log.events ++ entry.events.zipIdx (log.events.length + 1) := by
  simp [Log.events, List.zipIdx_append, Nat.add_comm]

theorem position_le {event : Event} {position : Nat} (member : (event, position) ∈ log.events) :
    1 ≤ position ∧ position ≤ log.events.length := by
  have := List.mem_zipIdx member
  simp [Log.events] at *
  omega

theorem events_sorted : log.events.Pairwise (·.2 < ·.2) := by
  have := List.pairwise_lt_range' (s := 1) (n := (log.flatMap (·.events)).length) (step := 1)
  rw [← List.zipIdx_map_snd 1 (log.flatMap (·.events)), List.pairwise_map] at this
  exact this

/-- A position names one event. -/
theorem position_unique {a b : Event} {position : Nat} (ha : (a, position) ∈ log.events) (hb : (b, position) ∈ log.events) :
    a = b := by
  have := events_sorted (log := log)
  obtain ⟨earlier, later, split⟩ := List.append_of_mem ha
  rw [split] at this hb
  simp [List.pairwise_append] at this hb
  grind

/-- The current value of a key is that of its last event. -/
theorem current_eq_some {key : Key} {value : Value} {position : Nat} : log.current key = some (value, position) ↔
    (⟨key, some value⟩, position) ∈ log.events ∧
      ∀ event later, (event, later) ∈ log.events → event.key = key → later ≤ position := by
  have sorted := events_sorted (log := log)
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
    Log.current (log ++ [entry]) key = log.current key := by
  have : (entry.events.zipIdx (log.events.length + 1)).findRev? (·.1.key = key) = none := by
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
    (∃ rest, event = ⟨"handled" :: rest, some (.position (log.events.length + 1))⟩ ∧ log.value event.key = none) ∨
      (event.value = none ∧ event.key.head? ∈ ["handled", "failed", "request", "command"].map some) := by
  simp only [Configuration.begin, List.mem_append, List.mem_map, List.mem_filter, List.mem_eraseDups,
    List.mem_flatMap] at member
  rcases member with ⟨key, ⟨⟨app, _, type, _, rfl⟩, h⟩, rfl⟩ | ⟨key, h, rfl⟩
  · exact .inl ⟨_, rfl, by simpa using h⟩
  · exact .inr ⟨rfl, by simp at h ⊢; grind⟩

/-- A call publishes what its app may publish, after its progress if it handles an event, or it fails. -/
theorem called {name : String} {request : Option String} :
    (∃ app type input position events, log.next name app = some (type, input, position) ∧ (∀ event ∈ events, app.may event.key) ∧
      Transaction.run code log (.call name request) = ⟨["handled", name] ++ type, some (.position position)⟩ :: events) ∨
    (∃ app : App, ∀ event ∈ Transaction.run code log (.call name request), app.may event.key) ∨
    (∀ event ∈ Transaction.run code log (.call name request), ∃ type, event.key = ["failed", name] ++ type) := by
  cases h : Transaction.run code log (.call name request) with
  | nil => exact .inr (.inr (by simp))
  | cons first rest =>
    have member : first ∈ Transaction.run code log (.call name request) := by simp [h]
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
        exact .inr (.inr fun event member => ⟨[], by split at member <;> simp_all⟩)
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
    | .answer position _ => ∃ request, (request, position) ∈ log.events ∧
        (log.current request.key).map (·.2) = some position ∧ request.key.head? ∈ [some "request", some "command"] ∧
        (event.key.head? ∈ [some "answer", some "command-answer"] ∨ event = ⟨request.key, none⟩)
    | .call name _ => (∃ app : App, app.may event.key) ∨ (∃ type, event.key = ["failed", name] ++ type) ∨
        ∃ app type input position, log.next name app = some (type, input, position) ∧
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
    refine ⟨request, this, by simpa [guard_eq_some] using current, ?_⟩
    simp [List.lookup] at lookup member ⊢
    grind
  | call name request =>
    rcases called (code := code) (log := log) (name := name) (request := request) with
      ⟨app, type, input, position, events, next, allowed, run⟩ | ⟨app, allowed⟩ | failed
    · rw [run, List.mem_cons] at member
      rcases member with rfl | member
      · exact .inr (.inr ⟨app, type, input, position, next, rfl⟩)
      · exact .inl ⟨app, allowed event member⟩
    · exact .inl ⟨app, allowed event member⟩
    · exact .inr (.inl (failed event member))

/-! ## Configurations -/

/-- The numbers of the configurations in the order of the log. -/
def Log.numbers (log : Log) : List Nat := log.events.filterMap fun (event, _) =>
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
  | call => rcases h with ⟨_, h⟩ | ⟨_, h⟩ | ⟨_, _, _, _, _, rfl⟩ <;> simp_all [App.may, reserved]

theorem numbers_other {entry : Entry} (other : ∀ event ∈ entry.events, event.key ≠ ["configuration"]) :
    Log.numbers (log ++ [entry]) = log.numbers := by
  rw [Log.numbers, events_append, List.filterMap_append]
  suffices h : (entry.events.zipIdx (log.events.length + 1)).filterMap _ = [] by rw [h, List.append_nil]; rfl
  rw [List.filterMap_eq_nil_iff]
  rintro ⟨event, position⟩ member
  have := other event (List.fst_mem_of_mem_zipIdx member)
  grind

theorem configuration_other {entry : Entry} (other : ∀ event ∈ entry.events, event.key ≠ ["configuration"]) :
    Log.configuration (log ++ [entry]) = log.configuration := by
  simp [Log.configuration, Log.value, current_append other]

/-- The configurations have the numbers 1, 2, 3 and so on, and the current one has the last number. -/
theorem numbered (valid : Valid code log) : log.numbers = List.range' 1 log.configuration.number := by
  refine valid_induction rfl ?_ valid
  intro log transaction _ ih
  by_cases deploys : ∃ event ∈ transaction.run code log, event.key = ["configuration"]
  · obtain ⟨event, member, key⟩ := deploys
    obtain ⟨c, rfl⟩ := only_deploy member key
    have number := (published member).1
    have run : Transaction.run code log (.deploy c) = ⟨["configuration"], some (.configuration c)⟩ :: c.begin log := by
      simp only [Transaction.run] at member ⊢
      split at member <;> simp_all
    rw [run]
    have configuration : Log.configuration (log ++ [⟨.deploy c, ⟨["configuration"], some (.configuration c)⟩ :: c.begin log⟩]) = c := by
      have : Log.current (log ++ [⟨.deploy c, ⟨["configuration"], some (.configuration c)⟩ :: c.begin log⟩]) ["configuration"] =
          some (.configuration c, log.events.length + 1) := by
        rw [current_eq_some, events_append]
        refine ⟨by simp, ?_⟩
        intro event later member key
        rcases List.mem_append.1 member with member | member
        · have := position_le member; omega
        · rw [List.zipIdx_cons, List.mem_cons] at member
          rcases member with h | member
          · cases h; exact Nat.le_refl _
          · exact absurd key (begin_other (List.fst_mem_of_mem_zipIdx member))
      simp [Log.configuration, Log.value, this]
    rw [configuration, number, List.range'_1_concat, ← ih, Log.numbers, events_append, List.filterMap_append,
      List.zipIdx_cons, List.filterMap_cons]
    have : ((c.begin log).zipIdx (log.events.length + 1 + 1)).filterMap (fun (event, _) =>
        match event with | ⟨["configuration"], some (.configuration c)⟩ => some c.number | _ => none) = [] := by
      rw [List.filterMap_eq_nil_iff]
      rintro ⟨event, position⟩ member
      have := begin_other (List.fst_mem_of_mem_zipIdx member)
      grind
    rw [this]
    simp [number, Log.numbers, Nat.add_comm]
  · have other : ∀ event ∈ transaction.run code log, event.key ≠ ["configuration"] := by
      intro event member key; exact deploys ⟨event, member, key⟩
    rw [numbers_other other, configuration_other other]; exact ih

/-! ## Answers -/

/-- Whether the event at a position is superseded or removed. -/
def Log.ended (log : Log) (position : Nat) : Prop :=
  ∀ event, (event, position) ∈ log.events → ∃ other later, (other, later) ∈ log.events ∧ other.key = event.key ∧ position < later

theorem ended_append {position : Nat} (held : position ≤ log.events.length) (ended : log.ended position) :
    Log.ended (log ++ [entry]) position := by
  intro event member
  rw [events_append, List.mem_append] at member
  rcases member with member | member
  · obtain ⟨other, later, member, rest⟩ := ended event member
    exact ⟨other, later, by rw [events_append]; exact List.mem_append_left _ member, rest⟩
  · have := List.mem_zipIdx member; omega

theorem answered_ends {position : Nat} {response : String} (answered : Transaction.run code log (.answer position response) ≠ []) :
    position ≤ log.events.length ∧ ¬ log.ended position ∧
      Log.ended (log ++ [⟨.answer position response, Transaction.run code log (.answer position response)⟩]) position := by
  obtain ⟨event, member⟩ := List.exists_mem_of_ne_nil _ answered
  obtain ⟨request, found, current, _, _⟩ := published member
  obtain ⟨⟨value, place⟩, held, same⟩ := Option.map_eq_some_iff.1 current
  rw [show place = position from same] at held
  have last := (current_eq_some.1 held).2
  refine ⟨(position_le found).2, ?_, ?_⟩
  · intro ended
    obtain ⟨other, later, member, same, less⟩ := ended request found
    exact absurd (last other later member same) (Nat.not_le.2 less)
  · have removed : ⟨request.key, none⟩ ∈ Transaction.run code log (.answer position response) := by
      simp only [Transaction.run, mem_getD] at member ⊢
      simp [Option.bind_eq_some_iff] at member ⊢
      obtain ⟨_, ⟨request', _, found', guarded, type, head, _, lookup, rfl⟩, _⟩ := member
      have same := List.find?_some found'
      simp at same
      subst same
      cases position_unique found (List.mem_of_find?_eq_some found')
      exact ⟨_, ⟨request, _, found', guarded, type, head, _, lookup, rfl⟩, by simp⟩
    intro event member
    have : event = request := by
      rw [events_append, List.mem_append] at member
      rcases member with member | member
      · exact position_unique member found
      · have := List.mem_zipIdx member; have := (position_le found).2; omega
    subst this
    obtain ⟨index, less, equal⟩ := List.mem_iff_getElem.1 removed
    refine ⟨⟨event.key, none⟩, log.events.length + 1 + index, ?_, rfl, ?_⟩
    · rw [events_append, List.mem_append]
      exact .inr (List.mem_iff_getElem.2 ⟨index, by simpa using less, by simp [equal]⟩)
    · have := (position_le found).2; omega

/-- A request is answered at most once, whoever has performed it and however often. -/
theorem answered_once {position : Nat} {first second : String} {answer : List Event} (answered : answer ≠ [])
    (valid : Valid code (before ++ [⟨.answer position first, answer⟩] ++ after ++ [entry]))
    (again : entry.transaction = .answer position second) : entry.events = [] := by
  have ⟨earlier, equal⟩ := valid_append.1 valid
  have start := (valid_append.1 (valid_prefix earlier)).2
  simp only at start
  subst start
  obtain ⟨held, _, ended⟩ := answered_ends answered
  have : position ≤ (Log.events (before ++ [⟨.answer position first, Transaction.run code before (.answer position first)⟩] ++ after)).length ∧
      Log.ended (before ++ [⟨.answer position first, Transaction.run code before (.answer position first)⟩] ++ after) position := by
    clear valid earlier equal
    induction after using append_induction with
    | nil => rw [List.append_nil]; exact ⟨by rw [events_append]; simp; omega, ended⟩
    | append after last ih =>
      rw [← List.append_assoc]
      exact ⟨by rw [events_append, List.length_append]; exact Nat.le_add_right_of_le ih.1, ended_append ih.1 ih.2⟩
  rw [equal, again]
  apply Classical.byContradiction
  intro nonempty
  exact (answered_ends nonempty).2.1 this.2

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
  | call name request =>
    rcases called (code := code) (log := log) (name := name) (request := request) with
      ⟨app, type, input, position, events, _, allowed, run⟩ | ⟨app, allowed⟩ | failed
    · rw [run]
      have other : ∀ event ∈ events, event.key.head? ≠ some "handled" := by
        intro event member; have := allowed event member; simp [App.may, reserved] at this; exact this.2.2.1
      exact List.pairwise_cons.2 ⟨fun b hb id _ key => absurd (by simp [key]) (other b hb), none_handled other⟩
    · exact none_handled fun event member => by have := allowed event member; simp [App.may, reserved] at this; exact this.2.2.1
    · exact none_handled fun event member => by obtain ⟨_, h⟩ := failed event member; simp [h]

/-- An app handles each event at most once, in the order of the log: the positions that it publishes increase. -/
theorem handled_increases (valid : Valid code log) {id : Key} {p₁ p₂ q₁ q₂ : Nat}
    (first : (⟨"handled" :: id, some (.position p₁)⟩, q₁) ∈ log.events)
    (second : (⟨"handled" :: id, some (.position p₂)⟩, q₂) ∈ log.events) (order : q₁ < q₂) : p₁ < p₂ := by
  suffices h : (∀ p q, (⟨"handled" :: id, some (.position p)⟩, q) ∈ log.events → p ≤ q) ∧
      ∀ p₁ p₂ q₁ q₂, (⟨"handled" :: id, some (.position p₁)⟩, q₁) ∈ log.events →
        (⟨"handled" :: id, some (.position p₂)⟩, q₂) ∈ log.events → q₁ < q₂ → p₁ < p₂ from h.2 _ _ _ _ first second order
  clear first second order
  refine valid_induction ?_ ?_ valid
  · exact ⟨fun _ _ h => absurd h List.not_mem_nil, fun _ _ _ _ h => absurd h List.not_mem_nil⟩
  intro log transaction _ ⟨bounded, increases⟩
  -- What a new event says about the old ones.
  have new : ∀ p, ⟨"handled" :: id, some (.position p)⟩ ∈ transaction.run code log → p ≤ log.events.length + 1 ∧
      ∀ p₁ q₁, (⟨"handled" :: id, some (.position p₁)⟩, q₁) ∈ log.events → p₁ < p := by
    intro p member
    have h := published member
    cases transaction with
    | deploy c =>
      rcases h.2 with h | h
      · cases h
      · rcases begin_published h with ⟨_, h, _⟩ | ⟨h, _⟩
        · cases h
          exact ⟨Nat.le_refl _, fun p₁ q₁ old => Nat.lt_succ_of_le (Nat.le_trans (bounded _ _ old) (position_le old).2)⟩
        · cases h
    | observe => obtain ⟨type, h, _, same⟩ := h; cases (List.cons.inj same).1; simp [observed] at h
    | answer => obtain ⟨_, _, _, _, h | h⟩ := h <;> simp at h
    | call name request =>
      rcases h with ⟨_, h⟩ | ⟨_, h⟩ | ⟨app, type, input, position, next, h⟩
      · simp [App.may, reserved] at h
      · simp at h
      · cases h
        obtain ⟨⟨event, place⟩, found, h⟩ := List.exists_of_findSome?_eq_some next
        obtain ⟨type', _, h⟩ := List.exists_of_findSome?_eq_some h
        split at h
        · rename_i handled current
          split at h
          · rename_i less
            cases h
            obtain ⟨⟨_, last⟩, current, same⟩ := Option.map_eq_some_iff.1 current
            cases (show _ = Value.position handled from same)
            have ⟨current, latest⟩ := current_eq_some.1 current
            refine ⟨Nat.le_succ_of_le (position_le found).2, fun p₁ q₁ old => Nat.lt_of_le_of_lt ?_ less.2⟩
            rcases Nat.lt_or_eq_of_le (latest _ _ old rfl) with less | rfl
            · exact Nat.le_of_lt (increases _ _ _ _ old current less)
            · cases position_unique old current; exact Nat.le_refl _
          · cases h
        · cases h
  constructor
  · intro p q member
    rw [events_append, List.mem_append] at member
    rcases member with member | member
    · exact bounded _ _ member
    · have := new p (List.fst_mem_of_mem_zipIdx member); have := List.mem_zipIdx member; omega
  · intro p₁ p₂ q₁ q₂ first second order
    rw [events_append, List.mem_append] at first second
    rcases first with first | first <;> rcases second with second | second
    · exact increases _ _ _ _ first second order
    · exact (new p₂ (List.fst_mem_of_mem_zipIdx second)).2 _ _ first
    · have := position_le second; have := List.mem_zipIdx first; omega
    · have distinct := handled_distinct (code := code) (log := log) transaction
      rw [List.pairwise_iff_getElem] at distinct
      simp only at first second
      obtain ⟨_, _, a⟩ := List.mem_zipIdx first
      obtain ⟨_, _, b⟩ := List.mem_zipIdx second
      have := distinct (q₁ - (log.events.length + 1)) (q₂ - (log.events.length + 1)) (by omega) (by omega) (by omega) id
        (by simp [← a]) (by simp [← b])
      simp [← a, ← b] at this

end Locket
