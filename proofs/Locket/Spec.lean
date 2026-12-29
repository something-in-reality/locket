/-!
# Specification

The log of a locket is that of one computer that runs one transaction after another and never fails.
-/

namespace Locket

/-- The type of a value and the segments of its id, such as `["stock", "apple"]`. A key is a prefix of the keys below it. -/
abbrev Key := List String

/-- An app as the configuration declares it. `handles` and `publishes` are prefixes of keys. -/
structure App where
  (component : String) (handles publishes : List Key)

/-- The desired state. `systems` contains the system of each host. -/
structure Configuration where
  (number : Nat) (systems : List (String × String)) (apps : List (String × App))

inductive Value
  | configuration (configuration : Configuration) | data (data : String)
  /-- An app has handled the events up to a position. -/
  | position (position : Nat)
  /-- An app begins with the events after this one. -/
  | start

/-- An event sets the value of a key, or removes it. -/
structure Event where
  (key : Key) (value : Option Value)

/-- An input from outside, or a call of an app. -/
inductive Transaction
  /-- A holder of the locket's key deploys a configuration. -/
  | deploy (configuration : Configuration)
  /-- A host publishes what it observes about itself. -/
  | observe (host : String) (events : List Event)
  /-- A host has performed the request or the command at a position. -/
  | answer (position : Nat) (response : String)
  /-- An app answers a web request or, if there is none, handles its next event. -/
  | call (app : String) (request : Option String)

/-- A transaction and what it has published. The first event has the position `position`, and each other one the next. -/
structure Entry where
  (position : Nat) (transaction : Transaction) (events : List Event)

deriving instance DecidableEq for App, Configuration, Value, Event, Transaction, Entry

abbrev Log := List Entry

inductive Input
  | event (position : Nat) (event : Event) | request (request : String)

/-- A component is a function of its input and of the current values. It returns the events that it publishes, or why it fails. -/
abbrev Component := Input → (Key → Option Value) → Except String (List Event)

/-- The events with their positions. -/
def Log.events (log : Log) : List (Event × Nat) := log.flatMap fun entry => entry.events.zipIdx entry.position

/-- The value and the position of the last event of a key, unless that event removes the key. -/
def Log.current (log : Log) (key : Key) : Option (Value × Nat) :=
  (log.events.findRev? (·.1.key = key)).bind fun (event, position) => event.value.map (·, position)

def Log.value (log : Log) (key : Key) : Option Value := (log.current key).map (·.1)

def Log.configuration (log : Log) : Configuration :=
  match log.value ["configuration"] with | some (.configuration c) => c | _ => ⟨0, [], []⟩

/-- The types that a host publishes about itself, and all types that no app publishes. -/
def observed := ["connected", "machine", "failed-unit"]
def reserved := ["configuration", "handled", "failed", "answer", "command-answer"] ++ observed

/-- Whether an app may publish an event of a key. -/
def App.may (app : App) (key : Key) : Bool :=
  app.publishes.any (·.isPrefixOf key) ∧ reserved.all (key.head? ≠ some ·)

/-- The events with which the apps of a configuration begin, and those that remove what the configuration no longer contains. -/
def Configuration.begin (c : Configuration) (log : Log) : List Event :=
  let handled := (c.apps.flatMap fun (name, app) => app.handles.map (["handled", name] ++ ·)).eraseDups
  let states := (log.events.map (·.1.key)).eraseDups.filter fun key =>
    (log.value key).isSome ∧ key.head? ∈ ["handled", "failed", "request", "command"].map some
  let removed := states.filter fun key => key ∉ handled ∧ ¬ c.apps.any (·.2.may key)
  (handled.filter (log.value · = none)).map (⟨·, some .start⟩) ++ removed.map (⟨·, none⟩)

/-- The position up to which an app has handled the events of a type. -/
def Log.handled (log : Log) (name : String) (type : Key) : Option Nat := match log.current (["handled", name] ++ type) with
  | some (.position handled, _) => some handled | some (.start, start) => some start | _ => none

/-- The first event that an app has not handled, and the prefix by which the app handles it. -/
def Log.next (log : Log) (name : String) (app : App) : Option (Key × Event × Nat) :=
  log.events.findSome? fun (event, position) => app.handles.findSome? fun type =>
    if type.isPrefixOf event.key ∧ (log.handled name type).any (· < position) then some (type, event, position) else none

/-- What a transaction publishes that runs after `log`: nothing, if it can't run. -/
def Transaction.run (code : String → Component) (log : Log) : Transaction → List Event
  | deploy c =>
    if c.number = log.configuration.number + 1 ∧ c.apps.countP (·.2.publishes.any (·.head? = some "step")) ≤ 1 then
      ⟨["configuration"], some (.configuration c)⟩ :: c.begin log
    else []
  | observe host events =>
    if events.all fun event => observed.any fun type => [type, host].isPrefixOf event.key then events else []
  | answer position response => Option.getD (dflt := []) do
    let (request, _) ← log.events.find? (·.2 = position)
    guard ((log.current request.key).map (·.2) = some position)
    let type ← [("request", "answer"), ("command", "command-answer")].lookup (← request.key.head?)
    return [⟨type :: request.key.tail, some (.data response)⟩, ⟨request.key, none⟩]
  | call name request => Option.getD (dflt := []) do
    let app ← log.configuration.apps.lookup name
    let (type, input, handled) ← match request with
      | some request => some ([], .request request, [])
      | none => do
        guard (app.handles.all fun type => log.value (["failed", name] ++ type) = none)
        let (type, event, position) ← log.next name app
        some (type, .event position event, [⟨["handled", name] ++ type, some (.position position)⟩])
    match code app.component input log.value with
    | .ok events => guard (events.all (app.may ·.key)); return handled ++ events
    | .error reason =>
      let key := ["failed", name] ++ type
      return if log.value key = none then [⟨key, some (.data reason)⟩] else []

/-- A log is valid if each transaction has published what it publishes after the entries before it, at positions after theirs.
There can be positions without an event. -/
def Valid (code : String → Component) (log : Log) : Prop := ∀ i, (_ : i < log.length) →
  log[i].events = log[i].transaction.run code (log.take i) ∧ ∀ event ∈ Log.events (log.take i), event.2 < log[i].position

instance : Decidable (Valid code log) := inferInstanceAs (Decidable (∀ i, (_ : i < _) → _ ∧ ∀ event ∈ _, _))

end Locket
