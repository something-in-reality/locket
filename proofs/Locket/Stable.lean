import Locket.Consequences
import Locket.Protocol

/-!
# Later events that a batch does not depend on

A transaction publishes the same after a page and after a longer log, if the batch does not conflict with what the log has more.
-/

namespace Locket.Protocol

variable {code : String → Component} {log view : Log} {entry : Entry} {rest : List (Event × Nat)}

/-! ## Current values -/

theorem current_split (split : log.events = view.events ++ rest) {key : Key} (other : ∀ event ∈ rest, event.1.key ≠ key) :
    log.current key = view.current key := by
  have : rest.findRev? (·.1.key = key) = none := by
    rw [List.findRev?_eq_find?_reverse, List.find?_eq_none]
    simpa using other
  rw [List.findRev?_eq_find?_reverse] at this
  unfold Log.current
  rw [split, List.findRev?_eq_find?_reverse, List.reverse_append, List.find?_append, this, List.findRev?_eq_find?_reverse]
  rfl

theorem value_split (split : log.events = view.events ++ rest) {key : Key} (other : ∀ event ∈ rest, event.1.key ≠ key) :
    log.value key = view.value key := by
  rw [Log.value, Log.value, current_split split other]

theorem mem_of_isSome {key : Key} (value : (log.value key).isSome) : ∃ event ∈ log.events, event.1.key = key := by
  obtain ⟨_, value⟩ := Option.isSome_iff_exists.1 value
  obtain ⟨_, current, _⟩ := Option.map_eq_some_iff.1 value
  obtain ⟨event, found, _⟩ := Option.bind_eq_some_iff.1 current
  rw [List.findRev?_eq_find?_reverse] at found
  exact ⟨event, List.mem_reverse.1 (List.mem_of_find?_eq_some found), by simpa using List.find?_some found⟩

/-- If an entry does not remove a key, the key has a value exactly if it had one, or the entry publishes it. -/
theorem isSome_append {key : Key} (kept : ∀ event ∈ entry.events, event.key = key → event.value ≠ none) :
    (Log.value (log ++ [entry]) key).isSome ↔ (log.value key).isSome ∨ ∃ event ∈ entry.events, event.key = key := by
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
theorem states_kept (before after : Log) (valid : Valid code (before ++ after))
    (other : ∀ event ∈ Log.events after, event.1.key ≠ ["configuration"]) (id : Key) :
    ((Log.value (before ++ after) ("handled" :: id)).isSome ↔ (Log.value before ("handled" :: id)).isSome) ∧
      ((Log.value before ("failed" :: id)).isSome → (Log.value (before ++ after) ("failed" :: id)).isSome) := by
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

/-! ## Transactions -/

theorem next_split (split : log.events = view.events ++ rest) {name : String} {app : App}
    (handled : ∀ type, log.handled name type = view.handled name type) {found : Key × Event × Nat}
    (next : view.next name app = some found) : log.next name app = some found := by
  unfold Log.next at next ⊢
  simp only [split, handled, List.findSome?_append, next, Option.some_or]

theorem run_congr {a b : Log} (same : a.events = b.events) (transaction : Transaction) :
    transaction.run code a = transaction.run code b := by
  have current : a.current = b.current := by unfold Log.current; rw [same]
  have value : a.value = b.value := by unfold Log.value; rw [current]
  have next : a.next = b.next := by unfold Log.next Log.handled; rw [same, current]
  cases transaction <;> simp only [Transaction.run, Configuration.begin, Log.configuration, same, current, value, next]
  congr

theorem answer_stable (split : log.events = view.events ++ rest) {position : Nat} {response : String}
    (nonempty : Transaction.run code view (.answer position response) ≠ [])
    (quiet : ∀ event ∈ rest, ∀ published ∈ Transaction.run code view (.answer position response), published.key ≠ event.1.key) :
    Transaction.run code log (.answer position response) = Transaction.run code view (.answer position response) := by
  obtain ⟨event, member⟩ := List.exists_mem_of_ne_nil _ nonempty
  simp only [Transaction.run, mem_getD] at member
  simp [Option.bind_eq_some_iff] at member
  obtain ⟨_, ⟨request, _, found, ⟨_, guarded⟩, type, head, other, lookup, rfl⟩, _⟩ := member
  have result : Transaction.run code view (.answer position response) =
      [⟨other :: request.key.tail, some (.data response)⟩, ⟨request.key, none⟩] := by
    simp [Transaction.run, found, guarded, head, lookup]
  rw [result] at quiet ⊢
  have current := current_split (key := request.key) split fun event member same =>
    quiet event member ⟨request.key, none⟩ (by simp) same.symm
  rw [← current] at guarded
  simp [Transaction.run, split, List.find?_append, found, guarded, head, lookup]

/-- A component that reads the values of `log`, wherever it runs. -/
abbrev reading (code : String → Component) (log : Log) : String → Component := fun name input _ => code name input log.value

theorem handle_stable (split : log.events = view.events ++ rest) {name : String} (c : log.configuration = view.configuration)
    (handled : ∀ type, log.handled name type = view.handled name type)
    (failed : ∀ app, view.configuration.apps.lookup name = some app → ∀ type ∈ app.handles,
      log.value (["failed", name] ++ type) = view.value (["failed", name] ++ type))
    (nonempty : Transaction.run (reading code log) view (.call name none) ≠ []) :
    Transaction.run code log (.call name none) = Transaction.run (reading code log) view (.call name none) := by
  cases found : view.configuration.apps.lookup name with
  | none => simp [Transaction.run, found] at nonempty
  | some app =>
    cases next : view.next name app with
    | none => simp [Transaction.run, found, next] at nonempty
    | some =>
      have same := failed app found
      have : (app.handles.all fun type => log.value (["failed", name] ++ type) = none) =
          app.handles.all fun type => view.value (["failed", name] ++ type) = none := by
        rw [Bool.eq_iff_iff]
        simp only [List.all_eq_true, decide_eq_true_eq]
        exact ⟨fun h type member => same type member ▸ h type member, fun h type member => (same type member).trans (h type member)⟩
      have type := (next_eq_some next).2.1
      simp only [Transaction.run, c, found, next, next_split split handled next, Option.bind_eq_bind, Option.bind_some]
      rw [this, same _ type]

theorem respond_stable (split : log.events = view.events ++ rest) {name request : String} (c : log.configuration = view.configuration)
    (failed : (view.value ["failed", name]).isSome → (log.value ["failed", name]).isSome)
    (quiet : ∀ event ∈ rest, ∀ published ∈ Transaction.run (reading code log) view (.call name (some request)),
      published.key ≠ event.1.key) :
    Transaction.run code log (.call name (some request)) = Transaction.run (reading code log) view (.call name (some request)) := by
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

theorem deploy_stable (split : log.events = view.events ++ rest) {c : Configuration} (nonempty : Transaction.run code view (.deploy c) ≠ [])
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
    · congr 1
      have new : (((rest.map (·.1.key)).removeAll (view.events.map (·.1.key))).eraseDups.filter fun key =>
          (log.value key).isSome ∧ key.head? ∈ ["handled", "failed", "request", "command"].map some) = [] := by
        rw [List.filter_eq_nil_iff]
        intro key member h
        simp only [List.mem_eraseDups, List.removeAll, List.mem_filter] at member
        simp only [decide_eq_true_eq] at h
        obtain ⟨other, held, equal⟩ := mem_of_isSome ((same _ h.2).1 h.1)
        have new := member.2
        simp at new
        exact new _ _ held equal
      rw [split, List.map_append, List.eraseDups_append, List.filter_append, new, List.append_nil]
      refine List.filter_congr fun key _ => ?_
      have := same key
      grind
  simp only [Transaction.run, configuration, begins]

/-- What a batch publishes is what its transaction publishes after a longer log, if the batch does not conflict with it. -/
theorem stable {pages : Page → Prop} {batch : Batch} {page : Page} {value : Key → Option Value}
    (computed : batch.Computed code pages page value) (valid : Valid code log) (split : log.events = page.log.events ++ rest)
    (quiet : ∀ event ∈ rest, ¬ batch.Conflicts event.1.key) (values : ∀ key, batch.hasRead key → log.value key = value key)
    (whole : page.isCurrent → ∃ before after, log = before ++ after ∧ before.events = page.log.events) :
    batch.transaction.run code log = batch.events := by
  have events := computed.reads _ values
  have unread : ∀ event ∈ rest, ∀ read ∈ batch.reads, ¬ read <+: event.1.key := fun event member read reads_ below =>
    quiet event member (.inl ⟨read, reads_, below⟩)
  have unpublished : ∀ event ∈ rest, ∀ published ∈ batch.events, published.key ≠ event.1.key := fun event member published h same =>
    quiet event member (.inr ⟨published, h, same⟩)
  have states := computed.states
  have nonempty : (∀ name request, batch.transaction ≠ .call name (some request)) → batch.events ≠ [] := fun other empty =>
    have ⟨name, request, same⟩ := computed.isEmpty empty
    other name request same
  have kept : (∀ event ∈ rest, event.1.key ≠ ["configuration"]) → page.isCurrent → ∀ id,
      ((log.value ("handled" :: id)).isSome ↔ (page.log.value ("handled" :: id)).isSome) ∧
        ((page.log.value ("failed" :: id)).isSome → (log.value ("failed" :: id)).isSome) := by
    intro other current id
    obtain ⟨before, after, rfl, same⟩ := whole current
    have value : before.value = page.log.value := by unfold Log.value Log.current; rw [same]
    rw [← value]
    refine states_kept before after valid ?_ id
    have : rest = Log.events after := by
      have : Log.events (before ++ after) = before.events ++ Log.events after := by simp [Log.events]
      rw [this, same] at split
      exact (List.append_cancel_left split).symm
    rwa [← this]
  cases transaction : batch.transaction with
  | observe => rw [transaction] at events; exact events.symm
  | answer position response =>
    have events : batch.events = Transaction.run code page.log (.answer position response) := by rw [transaction] at events; exact events
    rw [events]
    exact answer_stable split (events ▸ nonempty (by simp [transaction])) (events ▸ unpublished)
  | deploy c =>
    have events : batch.events = Transaction.run code page.log (.deploy c) := by rw [transaction] at events; exact events
    have nonempty := nonempty (by simp [transaction])
    have other : ∀ event ∈ rest, event.1.key ≠ ["configuration"] := by
      intro event member same
      refine unpublished event member ⟨["configuration"], some (.configuration c)⟩ ?_ same.symm
      rw [events] at nonempty ⊢
      simp only [Transaction.run] at nonempty ⊢
      split at nonempty <;> simp_all
    rw [events]
    refine deploy_stable split (events ▸ nonempty) (fun id => (kept other (computed.isCurrent.resolve_right (by simp [transaction])) id).1) ?_
      (events ▸ unpublished)
    intro event member head
    rw [transaction, Protocol.states] at states
    cases key : event.1.key with
    | nil => simp [key] at head
    | cons type id =>
      refine unread event member [type] (states (by simp [key] at head ⊢; exact head)) ?_
      rw [key]; exact ⟨id, rfl⟩
  | call name request =>
    rw [transaction] at events
    rw [transaction] at states
    have other : ∀ event ∈ rest, event.1.key ≠ ["configuration"] := fun event member same =>
      unread event member ["configuration"] (states (by cases request <;> simp [Protocol.states])) (same ▸ List.prefix_refl _)
    have configuration : log.configuration = page.log.configuration := by
      unfold Log.configuration; rw [value_split split other]
    rw [events]
    cases request with
    | none =>
      refine handle_stable split configuration (fun type => ?_) (fun app found type member => ?_)
        (events ▸ nonempty (by simp [transaction]))
      · unfold Log.handled
        rw [current_split split fun event member same => unread event member ["handled", name]
          (states (by simp [Protocol.states])) (same ▸ ⟨type, rfl⟩)]
      · refine value_split split fun event member' same => unread event member' (["failed", name] ++ type)
          (states ?_) (same ▸ List.prefix_refl _)
        simp [Protocol.states, found, member]
    | some request =>
      exact respond_stable split configuration
        (kept other (computed.isCurrent.resolve_right (by simp [transaction])) [name]).2 (events ▸ unpublished)

end Locket.Protocol
