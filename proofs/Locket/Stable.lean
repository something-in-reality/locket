import Locket.Consequences
import Locket.Protocol

/-!
# Later events that a batch does not depend on

A transaction publishes the same after a page and after a longer log, if the batch does not conflict with what the log has more.
-/

namespace Locket.Protocol

variable {code : String → Component} {log view rest : Log} {history : History} {entry : Entry}

/-! ## Current values -/

theorem current_split (split : log = view ++ rest) {key : Key} (other : ∀ event ∈ rest, event.1.key ≠ key) :
    log.current key = view.current key := by
  have : rest.findRev? (·.1.key = key) = none := by
    rw [List.findRev?_eq_find?_reverse, List.find?_eq_none]
    simpa using other
  rw [List.findRev?_eq_find?_reverse] at this
  unfold Log.current
  rw [split, List.findRev?_eq_find?_reverse, List.reverse_append, List.find?_append, this, List.findRev?_eq_find?_reverse]
  rfl

theorem value_split (split : log = view ++ rest) {key : Key} (other : ∀ event ∈ rest, event.1.key ≠ key) :
    log.value key = view.value key := by
  rw [Log.value, Log.value, current_split split other]

theorem mem_of_isSome {key : Key} (value : (log.value key).isSome) :
    ∃ event ∈ log, event.1.key = key ∧ log.isCurrent event.1 event.2 := by
  obtain ⟨_, value⟩ := Option.isSome_iff_exists.1 value
  obtain ⟨_, current, _⟩ := Option.map_eq_some_iff.1 value
  obtain ⟨event, found, held⟩ := Option.bind_eq_some_iff.1 current
  rw [List.findRev?_eq_find?_reverse] at found
  have same : event.1.key = key := by simpa using List.find?_some found
  obtain ⟨_, _, rfl⟩ := Option.map_eq_some_iff.1 held
  exact ⟨event, List.mem_reverse.1 (List.mem_of_find?_eq_some found), same, by simp [Log.isCurrent, same, current]⟩

/-- If an entry does not remove a key, the key has a value exactly if it had one, or the entry publishes it. -/
theorem isSome_append {key : Key} (kept : ∀ event ∈ entry.events, event.key = key → event.value ≠ none) :
    (Log.value (History.log (history ++ [entry])) key).isSome ↔ (history.log.value key).isSome ∨ ∃ event ∈ entry.events, event.key = key := by
  by_cases published : ∃ event ∈ entry.events, event.key = key
  · simp only [published, or_true, iff_true]
    obtain ⟨event, member, same⟩ := published
    unfold Log.value Log.current
    rw [events_append, List.findRev?_eq_find?_reverse, List.reverse_append, List.find?_append]
    cases found : (entry.events.zipIdx entry.position).reverse.find? (·.1.key = key) with
    | none =>
      rw [List.find?_eq_none] at found
      obtain ⟨index, less, equal⟩ := List.mem_iff_getElem.1 member
      have : (event, entry.position + index) ∈ entry.events.zipIdx entry.position :=
        List.mem_iff_getElem.2 ⟨index, by simpa using less, by simp [equal]⟩
      exact absurd same (by simpa using found _ (List.mem_reverse.2 this))
    | some last =>
      have member := List.fst_mem_of_mem_zipIdx (List.mem_reverse.1 (List.mem_of_find?_eq_some found))
      have same := List.find?_some found
      obtain ⟨value, h⟩ := Option.ne_none_iff_exists'.1 (kept _ member (by simpa using same))
      simp [h]
  · simp only [published, or_false]
    rw [Log.value, current_append fun event member same => published ⟨event, member, same⟩]
    rfl

/-- Only a deployment removes the progress or a failure of an app, or adds its progress. -/
theorem published_states {transaction : Transaction} (other : ∀ event ∈ transaction.run code log, event.key ≠ ["configuration"])
    {event : Event} (member : event ∈ transaction.run code log) (id : Key) :
    (event.key = "handled" :: id → event.value ≠ none ∧ (log.value event.key).isSome) ∧
      (event.key = "failed" :: id → event.value ≠ none) := by
  have h := published member
  cases transaction with
  | deploy c =>
    simp only [Transaction.run] at member other
    split at member <;> simp_all
  | observe => obtain ⟨type, observed_, _, h⟩ := h; constructor <;> intro key <;> simp [key, observed] at h observed_ <;> simp_all
  | answer =>
    obtain ⟨_, _, _, _, h | rfl⟩ := h <;> constructor <;> intro key <;> simp_all
  | call name request =>
    rcases h with ⟨_, h⟩ | ⟨_, _, rfl⟩ | ⟨app, type, input, position, next, rfl⟩
    · constructor <;> intro key <;> simp [App.may, reserved, key] at h
    · simp
    · refine ⟨fun _ => ⟨by simp, ?_⟩, by simp⟩
      obtain ⟨_, _, _, handled, _⟩ := next_eq_some next
      rcases handled_eq_some handled with ⟨_, current⟩ | current <;> simp only [Log.value, current] <;> rfl

/-- Without a deployment, a type of an app remains handled or not, and a failure remains. -/
theorem states_kept (before after : History) (valid : Valid code (before ++ after))
    (other : ∀ event ∈ after.log, event.1.key ≠ ["configuration"]) (id : Key) :
    ((Log.value (History.log (before ++ after)) ("handled" :: id)).isSome ↔ (before.log.value ("handled" :: id)).isSome) ∧
      ((before.log.value ("failed" :: id)).isSome → (Log.value (History.log (before ++ after)) ("failed" :: id)).isSome) := by
  induction after using append_induction with
  | nil => simp
  | append after last ih =>
    rw [← List.append_assoc, valid_append] at valid
    obtain ⟨valid, run, _⟩ := valid
    rw [events_append] at other
    have ih := ih valid fun event member => other event (List.mem_append_left _ member)
    have other : ∀ event ∈ last.events, event.key ≠ ["configuration"] := by
      intro event member
      obtain ⟨index, less, equal⟩ := List.mem_iff_getElem.1 member
      exact other (event, last.position + index) (List.mem_append_right _
        (List.mem_iff_getElem.2 ⟨index, by simpa using less, by simp [equal]⟩))
    rw [run] at other
    have states := fun event member => published_states other (event := event) member id
    rw [← run] at states
    rw [← List.append_assoc, isSome_append fun event member key => ((states event member).1 key).1,
      isSome_append fun event member key => (states event member).2 key]
    refine ⟨?_, fun h => .inl (ih.2 h)⟩
    rw [← ih.1]
    refine ⟨fun h => h.elim (·) (fun ⟨event, member, key⟩ => ?_), .inl⟩
    have := ((states event member).1 key).2
    rwa [key] at this

theorem mem_upto {position : Nat} {event : Event × Nat} : event ∈ upto position log ↔ event ∈ log ∧ event.2 ≤ position := by
  simp [upto]

/-- The events up to a position are followed by the others. -/
theorem split_at (sorted : log.Sorted) (position : Nat) : log = upto position log ++ log.filter (position < ·.2) := by
  unfold Log.Sorted at sorted
  unfold upto
  induction log with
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

/-! ## Expired events -/

theorem keeps_current {kept : Log} (keeps : Keeps log kept) : kept.current = log.current := by
  funext key
  rcases keeps.2 key with same | ⟨current, none⟩
  · unfold Log.current; rw [same]
  · rw [current, Log.current, none]; rfl

theorem keeps_value {kept : Log} (keeps : Keeps log kept) : kept.value = log.value := by
  unfold Log.value; rw [keeps_current keeps]

theorem unique (sorted : log.Sorted) {a b : Event × Nat} (ha : a ∈ log) (hb : b ∈ log) (same : a.2 = b.2) : a = b := by
  obtain ⟨a, p⟩ := a
  obtain ⟨b, q⟩ := b
  cases (show p = q from same)
  rw [position_unique sorted ha hb]

theorem isCurrent_iff {event : Event} {position : Nat} (sorted : log.Sorted) (member : (event, position) ∈ log) :
    log.isCurrent event position ↔ event.value ≠ none ∧ log.findRev? (·.1.key = event.key) = some (event, position) := by
  unfold Log.isCurrent Log.current
  cases found : log.findRev? (·.1.key = event.key) with
  | none => simp
  | some last =>
    rw [List.findRev?_eq_find?_reverse] at found
    have held := List.mem_reverse.1 (List.mem_of_find?_eq_some found)
    constructor
    · intro h
      obtain ⟨last, place⟩ := last
      simp at h
      obtain ⟨⟨value, h⟩, rfl⟩ := h
      cases position_unique sorted held member
      exact ⟨by simp [h], rfl⟩
    · rintro ⟨value, h⟩
      cases h
      obtain ⟨value, h⟩ := Option.ne_none_iff_exists'.1 value
      simp [h]

/-- A current event is kept. -/
theorem keeps_mem {kept : Log} (sorted : log.Sorted) (keeps : Keeps log kept) {event : Event × Nat} (member : event ∈ log)
    (current : log.isCurrent event.1 event.2) : event ∈ kept := by
  have ⟨value, found⟩ := (isCurrent_iff sorted member).1 current
  rcases keeps.2 event.1.key with same | ⟨none, _⟩
  · rw [found, List.findRev?_eq_find?_reverse] at same
    exact List.mem_reverse.1 (List.mem_of_find?_eq_some same)
  · simp [Log.isCurrent, none] at current

theorem filter_sublist {α} {kept list : List α} (sub : kept.Sublist list) (nodup : list.Nodup) {p : α → Bool}
    (all : ∀ x ∈ list, p x → x ∈ kept) : kept.filter p = list.filter p := by
  induction sub with
  | slnil => rfl
  | cons x sub ih =>
    rw [List.nodup_cons] at nodup
    have : ¬ p x := fun h => nodup.1 (sub.subset (all x (by simp) h))
    rw [List.filter_cons_of_neg this, ih nodup.2 fun y member => all y (by simp [member])]
  | cons_cons x sub ih =>
    rw [List.nodup_cons] at nodup
    have := ih nodup.2 fun y member h => by
      rcases List.mem_cons.1 (all y (by simp [member]) h) with rfl | held
      · exact absurd member nodup.1
      · exact held
    simp only [List.filter_cons, this]

theorem nodup (sorted : log.Sorted) : log.Nodup := by
  refine List.Pairwise.imp ?_ sorted
  intro a b less same; rw [same] at less; exact absurd less (Nat.lt_irrefl _)

/-- A transaction publishes the same if events are missing that are not current. -/
theorem run_keeps {kept events : Log} (sorted : log.Sorted) (keeps : Keeps log kept) (transaction : Transaction) :
    transaction.run code kept events = transaction.run code log events := by
  have current := keeps_current keeps
  have value := keeps_value keeps
  have configuration : kept.configuration = log.configuration := by unfold Log.configuration; rw [value]
  have isCurrent : kept.isCurrent = log.isCurrent := by unfold Log.isCurrent; rw [current]
  have next : kept.next = log.next := by unfold Log.next Log.handled; rw [current, isCurrent]
  cases transaction with
  | observe => rfl
  | call => simp only [Transaction.run, configuration, next, value]
  | deploy c =>
    have : c.begin kept = c.begin log := by
      unfold Configuration.begin
      simp only [value, isCurrent]
      congr 2
      refine filter_sublist keeps.1 (nodup sorted) fun event member h => ?_
      simp only [decide_eq_true_eq] at h
      exact keeps_mem sorted keeps member h.1
    simp only [Transaction.run, configuration, this]
  | answer position response =>
    simp only [Transaction.run, isCurrent]
    cases found : log.find? (·.2 = position) with
    | none =>
      have : kept.find? (·.2 = position) = none := by
        rw [List.find?_eq_none] at found ⊢
        exact fun event member => found event (keeps.1.subset member)
      rw [this]
    | some event =>
      have member := List.mem_of_find?_eq_some found
      have place := List.find?_some found
      cases found' : kept.find? (·.2 = position) with
      | some other =>
        have place' := List.find?_some found'
        rw [unique sorted (keeps.1.subset (List.mem_of_find?_eq_some found')) member (by simp at place place'; omega)]
      | none =>
        have : ¬ log.isCurrent event.1 position := by
          intro h
          simp at place
          have := keeps_mem sorted keeps member (place ▸ h)
          rw [List.find?_eq_none] at found'
          exact absurd place (by simpa using found' event this)
        obtain ⟨event, _⟩ := event
        simp [this, guard, failure]

/-! ## Transactions -/

theorem findSome_filter {α β} {list : List α} {p : α → Bool} {f g : α → Option β} (same : ∀ x ∈ list, p x → f x = g x)
    (none : ∀ x ∈ list, ¬ p x → f x = none) : list.findSome? f = (list.filter p).findSome? g := by
  induction list with
  | nil => rfl
  | cons x list ih =>
    have ih := ih (fun y member => same y (by simp [member])) fun y member => none y (by simp [member])
    by_cases h : p x
    · rw [List.filter_cons_of_pos h, List.findSome?_cons, List.findSome?_cons, same x (by simp) h, ih]
    · rw [List.filter_cons_of_neg h, List.findSome?_cons, none x (by simp) h, ih]

theorem findSome_congr {α β} {list : List α} {f g : α → Option β} (same : ∀ x ∈ list, f x = g x) : list.findSome? f = list.findSome? g := by
  have := findSome_filter (p := fun _ => true) (fun x member _ => same x member) (by simp)
  rwa [List.filter_eq_self.2 (by simp)] at this

/-- An app takes the same event from a page, if the events that the page does not have are not current. -/
theorem next_page {page events : Log} {name : String} {app : App} {expired : List Nat} {position : Nat}
    {found : Key × Event × Nat} (sorted : log.Sorted) (handled : ∀ type ∈ app.handles, log.handled name type = page.handled name type)
    (same : events = (upto position log).filter (·.2 ∉ expired))
    (old : ∀ event ∈ log, event.2 ∈ expired → ¬ log.isCurrent event.1 event.2)
    (next : page.next events name app expired = some found) : log.next log name app expired = some found := by
  have first {f g : Event × Nat → Option (Key × Event × Nat)} (next : events.findSome? g = some found)
      (kept : ∀ event ∈ upto position log, event.2 ∉ expired → f event = g event)
      (none : ∀ event ∈ upto position log, event.2 ∈ expired → f event = none) : log.findSome? f = some found := by
    rw [same] at next
    rw [split_at sorted position, List.findSome?_append, findSome_filter (p := (·.2 ∉ expired)) (g := g), next]
    · rfl
    · simpa using fun event place member => kept (event, place) member
    · simpa using fun event place member => none (event, place) member
  refine first next (fun event _ h => ?_) fun event member h => ?_
  · refine findSome_congr fun type member => ?_
    simp [handled type member, h]
  · have := old event (mem_upto.1 member).1 h
    simp [h, this]

theorem answer_stable (split : log = view ++ rest) {position : Nat} {response : String}
    (nonempty : Transaction.run code view (.answer position response) ≠ [])
    (quiet : ∀ event ∈ rest, ∀ published ∈ Transaction.run code view (.answer position response), published.key ≠ event.1.key) :
    Transaction.run code log (.answer position response) = Transaction.run code view (.answer position response) := by
  obtain ⟨event, member⟩ := List.exists_mem_of_ne_nil _ nonempty
  simp only [Transaction.run, mem_getD] at member
  simp [Option.bind_eq_some_iff] at member
  obtain ⟨_, ⟨request, place, found, ⟨_, guarded⟩, type, head, other, lookup, rfl⟩, _⟩ := member
  have result : Transaction.run code view (.answer position response) =
      [⟨other :: request.key.tail, some (.data response)⟩, ⟨request.key, none⟩] := by
    simp [Transaction.run, found, guarded, head, lookup]
  rw [result] at quiet ⊢
  have current := current_split (key := request.key) split fun event member same =>
    quiet event member ⟨request.key, none⟩ (by simp) same.symm
  rw [show view.isCurrent request position = log.isCurrent request position by simp only [Log.isCurrent, current]] at guarded
  have found : log.find? (·.2 = position) = some (request, place) := by rw [split, List.find?_append, found]; rfl
  simp [Transaction.run, found, guarded, head, lookup]

/-- A component that reads the values of `log`, wherever it runs. -/
abbrev reading (code : String → Component) (log : Log) : String → Component := fun name input _ => code name input log.value

theorem handle_stable {events : Log} {expired : List Nat} {position : Nat} (sorted : log.Sorted) {name : String}
    (c : log.configuration = view.configuration) 
    (handled : ∀ app, view.configuration.apps.lookup name = some app → ∀ type ∈ app.handles, log.handled name type = view.handled name type)
    (failed : ∀ app, view.configuration.apps.lookup name = some app → ∀ type ∈ app.handles,
      log.value (["failed", name] ++ type) = view.value (["failed", name] ++ type))
    (same : events = (upto position log).filter (·.2 ∉ expired))
    (old : ∀ event ∈ log, event.2 ∈ expired → ¬ log.isCurrent event.1 event.2)
    (nonempty : Transaction.run (reading code log) view (.call name none expired) events ≠ []) :
    Transaction.run code log (.call name none expired) = Transaction.run (reading code log) view (.call name none expired) events := by
  cases found : view.configuration.apps.lookup name with
  | none => simp [Transaction.run, found] at nonempty
  | some app =>
    cases next : view.next events name app expired with
    | none => simp [Transaction.run, found, next] at nonempty
    | some =>
      have equal := failed app found
      have : (app.handles.all fun type => log.value (["failed", name] ++ type) = none) =
          app.handles.all fun type => view.value (["failed", name] ++ type) = none := by
        rw [Bool.eq_iff_iff]
        simp only [List.all_eq_true, decide_eq_true_eq]
        exact ⟨fun h type member => equal type member ▸ h type member, fun h type member => (equal type member).trans (h type member)⟩
      have type := (next_eq_some next).2.1
      simp only [Transaction.run, c, found, next, next_page sorted (handled app found) same old next, Option.bind_eq_bind, Option.bind_some]
      rw [this, equal _ type]

theorem respond_stable {events : Log} {expired : List Nat} (split : log = view ++ rest) {name request : String} (c : log.configuration = view.configuration)
    (failed : (view.value ["failed", name]).isSome → (log.value ["failed", name]).isSome)
    (quiet : ∀ event ∈ rest, ∀ published ∈ Transaction.run (reading code log) view (.call name (some request) expired) events,
      published.key ≠ event.1.key) :
    Transaction.run code log (.call name (some request) expired) = Transaction.run (reading code log) view (.call name (some request) expired) events := by
  cases found : view.configuration.apps.lookup name with
  | none => simp [Transaction.run, c, found]
  | some app =>
    cases result : code app.component (.request request) log.value with
    | ok events => simp [Transaction.run, c, found, result]
    | error reason =>
      cases value : view.value ["failed", name] with
      | some =>
        obtain ⟨_, h⟩ := Option.isSome_iff_exists.1 (failed (by simp [value]))
        simp [Transaction.run, c, found, result, value, h]
      | none =>
        have : log.value ["failed", name] = none := by
          rw [← value]
          refine value_split split fun event member same => quiet event member ⟨["failed", name], some (.data reason)⟩ ?_ same.symm
          simp [Transaction.run, found, result, value]
        simp [Transaction.run, c, found, result, value, this]

theorem deploy_stable (split : log = view ++ rest) {c : Configuration} (nonempty : Transaction.run code view (.deploy c) ≠ [])
    (handled : ∀ id, (log.value ("handled" :: id)).isSome ↔ (view.value ("handled" :: id)).isSome)
    (states : ∀ event ∈ rest, event.1.key.head? ∉ [some "failed", some "request", some "command"])
    (quiet : ∀ event ∈ rest, ∀ published ∈ Transaction.run code view (.deploy c), published.key ≠ event.1.key) :
    Transaction.run code log (.deploy c) = Transaction.run code view (.deploy c) := by
  have configuration : log.configuration = view.configuration := by
    unfold Log.configuration
    rw [value_split split fun event member same => quiet event member ⟨["configuration"], some (.configuration c)⟩ ?_ same.symm]
    simp only [Transaction.run] at nonempty ⊢
    split at nonempty <;> simp_all
  have same : ∀ key : Key, key.head? ∈ ["handled", "failed", "request", "command"].map some →
      ((log.value key).isSome ↔ (view.value key).isSome) := by
    intro key head
    cases key with
    | nil => simp at head
    | cons type id =>
      by_cases progress : type = "handled"
      · subst progress; exact handled id
      · rw [value_split split fun event member same => states event member (by simp [same]; simp at head; grind)]
  have begins : c.begin log = c.begin view := by
    unfold Configuration.begin
    dsimp only
    congr 2
    · refine List.filter_congr fun key member => ?_
      simp only [List.mem_eraseDups, List.mem_flatMap, List.mem_map] at member
      obtain ⟨⟨name, _⟩, _, type, _, rfl⟩ := member
      have := handled (name :: type)
      simp only [List.cons_append, List.nil_append, decide_eq_decide, ← Option.not_isSome_iff_eq_none]
      exact not_congr this
    · have removes : ∀ key : Key, key.head? ∈ ["handled", "failed", "request", "command"].map some →
          key ∉ (c.apps.flatMap fun (name, app) => app.handles.map (["handled", name] ++ ·)).eraseDups →
          ¬ c.apps.any (·.2.may key) → (view.value key).isSome → ∀ event ∈ rest, event.1.key ≠ key := by
        intro key head unhandled other value event member same
        obtain ⟨last, held, equal, current⟩ := mem_of_isSome value
        subst equal
        refine quiet event member ⟨last.1.key, none⟩ ?_ same.symm
        have : ⟨last.1.key, none⟩ ∈ c.begin view := by
          refine List.mem_append_right _ (List.mem_map.2 ⟨last, List.mem_filter.2 ⟨held, ?_⟩, rfl⟩)
          simp only [decide_eq_true_eq]
          exact ⟨current, head, unhandled, other⟩
        simp only [Transaction.run] at nonempty ⊢
        split at nonempty
        · rename_i h; rw [ite_eq_left h]; exact List.mem_cons_of_mem _ this
        · exact absurd rfl nonempty
      have isSome : ∀ event : Event × Nat, log.isCurrent event.1 event.2 → (log.value event.1.key).isSome := by
        intro event h; simp only [Log.isCurrent, decide_eq_true_eq] at h; simp only [Log.value]
        cases current : log.current event.1.key <;> simp [current] at h ⊢
      have isSome' : ∀ event : Event × Nat, view.isCurrent event.1 event.2 → (view.value event.1.key).isSome := by
        intro event h; simp only [Log.isCurrent, decide_eq_true_eq] at h; simp only [Log.value]
        cases current : view.current event.1.key <;> simp [current] at h ⊢
      conv => lhs; arg 2; rw [split]
      rw [List.filter_append, List.filter_eq_nil_iff (l := rest) |>.2, List.append_nil]
      · refine List.filter_congr fun event _ => ?_
        rw [decide_eq_decide]
        refine and_congr_left fun ⟨head, unhandled, other⟩ => ?_
        have equal (h : (view.value event.1.key).isSome) : log.isCurrent event.1 event.2 = view.isCurrent event.1 event.2 := by
          simp only [Log.isCurrent, current_split split (removes _ head unhandled other h)]
        exact ⟨fun h => equal ((same _ head).1 (isSome _ h)) ▸ h, fun h => (equal (isSome' _ h)).symm ▸ h⟩
      · intro event member h
        simp only [decide_eq_true_eq] at h
        exact removes _ h.2.1 h.2.2.1 h.2.2.2 ((same _ h.2.1).1 (isSome _ h.1)) event member rfl
  simp only [Transaction.run, configuration, begins]

/-- What a batch publishes is what its transaction publishes after a longer history, if the batch does not conflict with it. -/
theorem stable {pages : Page → Prop} {batch : Batch} {page next : Page} {value : Key → Option Value} (before after : History)
    (computed : batch.Computed code pages page next value) (valid : Valid code (before ++ after)) (keeps : Keeps before.log page.log)
    (quiet : ∀ event ∈ after.log, ¬ batch.Conflicts event.1.key)
    (values : ∀ key, batch.hasRead key → (History.log (before ++ after)).value key = value key)
    (following : ∀ name expired, batch.transaction = .call name none expired →
      next.log = (upto next.position (History.log (before ++ after))).filter (·.2 ∉ expired) ∧
        ∀ event ∈ (History.log (before ++ after)), event.2 ∈ expired → ¬ (History.log (before ++ after)).isCurrent event.1 event.2) :
    batch.transaction.run code (History.log (before ++ after)) = batch.events := by
  have sorted' := sorted (valid_prefix valid)
  have events := computed.reads _ values
  rw [run_keeps sorted' keeps] at events
  have configuration : page.log.configuration = before.log.configuration := by
    unfold Log.configuration; rw [keeps_value keeps]
  have split : (History.log (before ++ after)) = before.log ++ after.log := by simp [History.log]
  have unread : ∀ event ∈ after.log, ∀ read ∈ batch.reads, ¬ read <+: event.1.key := fun event member read reads_ below =>
    quiet event member (.inl ⟨read, reads_, below⟩)
  have unpublished : ∀ event ∈ after.log, ∀ published ∈ batch.events, published.key ≠ event.1.key := fun event member published h same =>
    quiet event member (.inr ⟨published, h, same⟩)
  have states := computed.states
  rw [configuration] at states
  have nonempty : (∀ name request expired, batch.transaction ≠ .call name (some request) expired) → batch.events ≠ [] :=
    fun other empty => have ⟨name, request, expired, same⟩ := computed.isEmpty empty; other name request expired same
  have kept (other : ∀ event ∈ after.log, event.1.key ≠ ["configuration"]) := states_kept before after valid other
  cases transaction : batch.transaction with
  | observe => rw [transaction] at events; exact events.symm
  | answer position response =>
    have events : batch.events = Transaction.run code before.log (.answer position response) := by rw [transaction] at events; exact events
    rw [events]
    exact answer_stable split (events ▸ nonempty (by simp [transaction])) (events ▸ unpublished)
  | deploy c =>
    have events : batch.events = Transaction.run code before.log (.deploy c) := by rw [transaction] at events; exact events
    have nonempty := nonempty (by simp [transaction])
    have other : ∀ event ∈ after.log, event.1.key ≠ ["configuration"] := by
      intro event member same
      refine unpublished event member ⟨["configuration"], some (.configuration c)⟩ ?_ same.symm
      rw [events] at nonempty ⊢
      simp only [Transaction.run] at nonempty ⊢
      split at nonempty <;> simp_all
    rw [events]
    refine deploy_stable split (events ▸ nonempty) (fun id => (kept other id).1) ?_ (events ▸ unpublished)
    intro event member head
    rw [transaction, Protocol.states] at states
    cases key : event.1.key with
    | nil => simp [key] at head
    | cons type id =>
      refine unread event member [type] (states (by simp [key] at head ⊢; exact head)) ?_
      rw [key]; exact ⟨id, rfl⟩
  | call name request expired =>
    rw [transaction] at events
    rw [transaction] at states
    have other : ∀ event ∈ after.log, event.1.key ≠ ["configuration"] := fun event member same =>
      unread event member ["configuration"] (states (by cases request <;> simp [Protocol.states])) (same ▸ List.prefix_refl _)
    have configuration : (History.log (before ++ after)).configuration = before.log.configuration := by
      unfold Log.configuration; rw [value_split split other]
    rw [events]
    cases request with
    | none =>
      have ⟨same, old⟩ := following name expired transaction
      refine handle_stable (sorted valid) configuration (fun app found type member => ?_) (fun app found type member => ?_) same old
        (events ▸ nonempty (by simp [transaction]))
      · unfold Log.handled
        rw [current_split split fun event member' same => unread event member' (["handled", name] ++ type)
          (states ?_) (same ▸ List.prefix_refl _)]
        simp [Protocol.states, found, member]
      · refine value_split split fun event member' same => unread event member' (["failed", name] ++ type)
          (states ?_) (same ▸ List.prefix_refl _)
        simp [Protocol.states, found, member]
    | some request => exact respond_stable split configuration (kept other [name]).2 (events ▸ unpublished)

end Locket.Protocol
