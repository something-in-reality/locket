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
  /-- An app answers a web request or, if there is none, handles its next event. It does not receive the events at the
  positions `expired`, which have been deleted. -/
  | call (app : String) (request : Option String) (expired : List Nat := [])

/-- A transaction and what it has published. The first event has the position `position`, and each other one the next. -/
structure Entry where
  (position : Nat) (transaction : Transaction) (events : List Event)

deriving instance DecidableEq for App, Configuration, Value, Event, Transaction, Entry

/-- The events with their positions. -/
abbrev Log := List (Event × Nat)
abbrev History := List Entry

def History.log (history : History) : Log := history.flatMap fun entry => entry.events.zipIdx entry.position

inductive Input
  | event (position : Nat) (event : Event) | request (request : String)

/-- A component is a function of its input and of the current values. It returns the events that it publishes, or why it fails. -/
abbrev Component := Input → (Key → Option Value) → Except String (List Event)

/-- The value and the position of the last event of a key, unless that event removes the key. -/
def Log.current (log : Log) (key : Key) : Option (Value × Nat) :=
  (log.findRev? (·.1.key = key)).bind fun (event, position) => event.value.map (·, position)

/-- Whether the event at a position has the current value of its key. -/
def Log.isCurrent (log : Log) (event : Event) (position : Nat) : Bool := (log.current event.key).map (·.2) = some position

def Log.value (log : Log) (key : Key) : Option Value := (log.current key).map (·.1)

def Log.configuration (log : Log) : Configuration :=
  match log.value ["configuration"] with | some (.configuration c) => c | _ => ⟨0, [], []⟩

/-- The types that a host publishes about itself, and all types that no app publishes. -/
def observed := ["connected", "machine", "failed-unit"]
def reserved := ["configuration", "handled", "failed", "answer", "output"] ++ observed

/-- Whether an app may publish an event of a key. -/
def App.may (app : App) (key : Key) : Bool :=
  app.publishes.any (·.isPrefixOf key) ∧ reserved.all (key.head? ≠ some ·)

/-- The events with which the apps of a configuration begin, and those that remove what the configuration no longer contains. -/
def Configuration.begin (c : Configuration) (log : Log) : List Event :=
  let handled := (c.apps.flatMap fun (name, app) => app.handles.map (["handled", name] ++ ·)).eraseDups
  let removed := log.filter fun (event, position) => log.isCurrent event position ∧
    event.key.head? ∈ ["handled", "failed", "request", "command"].map some ∧ event.key ∉ handled ∧ ¬ c.apps.any (·.2.may event.key)
  (handled.filter (log.value · = none)).map (⟨·, some .start⟩) ++ removed.map (⟨·.1.key, none⟩)

/-- The position up to which an app has handled the events of a type. -/
def Log.handled (log : Log) (name : String) (type : Key) : Option Nat := match log.current (["handled", name] ++ type) with
  | some (.position handled, _) => some handled | some (.start, start) => some start | _ => none

/-- The prefix of the events of a type that an app receives. It receives the outcomes only of its own requests and commands. -/
def received (name : String) (type : Key) : Key := if type = ["answer"] ∨ type = ["output"] then type ++ [name] else type

/-- The first of `events` that an app has not handled, and the prefix by which the app handles it. A current event does not expire. -/
def Log.next (log events : Log) (name : String) (app : App) (expired : List Nat) : Option (Key × Event × Nat) :=
  events.findSome? fun (event, position) => app.handles.findSome? fun type =>
    if (received name type).isPrefixOf event.key ∧ (log.handled name type).any (· < position) ∧ (position ∈ expired → log.isCurrent event position)
    then some (type, event, position) else none

/-- What a transaction publishes that runs after `log`: nothing, if it can't run. An app takes its next event from `events`. -/
def Transaction.run (code : String → Component) (log : Log) (transaction : Transaction) (events := log) : List Event :=
  match transaction with
  | deploy c =>
    if c.number = log.configuration.number + 1 ∧
        ["step", "switched"].all fun type => c.apps.countP (·.2.publishes.any (·.head? = some type)) ≤ 1 then
      ⟨["configuration"], some (.configuration c)⟩ :: c.begin log
    else []
  | observe host states =>
    if states.all fun event => observed.any fun type => [type, host].isPrefixOf event.key then states else []
  | answer position response => Option.getD (dflt := []) do
    let (request, _) ← log.find? (·.2 = position)
    guard (log.isCurrent request position)
    let type ← [("request", "answer"), ("command", "output")].lookup (← request.key.head?)
    return [⟨type :: request.key.tail, some (.data response)⟩, ⟨request.key, none⟩]
  | call name request expired => Option.getD (dflt := []) do
    let app ← log.configuration.apps.lookup name
    let (type, input, handled) ← match request with
      | some request => some ([], .request request, [])
      | none => do
        guard (app.handles.all fun type => log.value (["failed", name] ++ type) = none)
        let (type, event, position) ← log.next events name app expired
        some (type, .event position event, [⟨["handled", name] ++ type, some (.position position)⟩])
    match code app.component input log.value with
    | .ok published => guard (published.all (app.may ·.key)); return handled ++ published
    | .error reason =>
      let key := ["failed", name] ++ type
      return if log.value key = none then [⟨key, some (.data reason)⟩] else []

/-- A history is valid if each transaction has published what it publishes after the entries before it, at positions after theirs.
There can be positions without an event. -/
def Valid (code : String → Component) (history : History) : Prop := ∀ i, (_ : i < history.length) →
  history[i].events = history[i].transaction.run code (History.log (history.take i)) ∧
    ∀ event ∈ History.log (history.take i), event.2 < history[i].position

instance : Decidable (Valid code history) := inferInstanceAs (Decidable (∀ i, (_ : i < _) → _ ∧ ∀ event ∈ _, _))

end Locket
