import Locket.Code.App
import Locket.Code.LogReturns
import Locket.Run

/-!
# Example run of the code

The translated functions, evaluated on the definitions of the standard library. The steps are those of `Step`.
-/

namespace Locket.Code.Example

open Aeneas Aeneas.Std Result locket Locket.Examples Locket.Protocol.Example

def clone : core.clone.Clone Value := { clone := ok }

def vec {T : Type} (l : List T) : alloc.vec.Vec T :=
  if h : l.length ≤ Usize.max then .from l h else .new T

/-- A batch of the protocol for the code. Each event has the size `size`. -/
def batch (b : Protocol.Batch) (after : Nat) (size : Usize) : log_rs.Batch Value :=
  { id := ⟨BitVec.ofNat _ b.id⟩, after := ⟨BitVec.ofNat _ after⟩, reads := vec (b.reads.map fun key => vec key),
    events := vec (b.events.map fun event => {
      key := vec event.key, is_removal := event.value.isNone, events := vec [], blobs := vec [], size
      value := event.value.getD (.data "") }) }

abbrev Files := alloc.collections.btree.map.BTreeMap key_rs.Position (log_rs.File Value) alloc.alloc.Global

/-- A process opens the log. -/
def «open» (files : Files) : Result (log_rs.Log Value × Files) := do
  let n ← log_rs.next files
  let file ← log_rs.File.opening Value n
  let files : Files := ⟨files.entries ++ [(file.first, file)]⟩
  let result ← log_rs.Log.open files ⟨[]⟩
  match result with
  | .Ok log => ok (log, files)
  | .Err _ => fail .panic

/-- A process writes, and the storage creates the file. -/
def write (log : log_rs.Log Value) (files : Files) (now : U64) : Result (log_rs.Log Value × Files) := do
  let (action, log) ← log_rs.Log.poll clone log now
  match action with
  | .Create _ file =>
    let log ← log_rs.Log.created clone log
    ok (log, ⟨files.entries ++ [(file.first, file)]⟩)
  | _ => fail .panic

/-- The result of a call, if it returns. -/
def get {T : Type} (r : Result T) : Option T := match r.match with | .ok a => some a | _ => none

def position : core.result.Result key_rs.Position log_rs.Rejection → Option Nat
  | .Ok position => some position.val
  | .Err _ => none

/-- Two processes. The second one opens the log, and receives the batch again that the first one has written. A batch that has not
read this one conflicts. -/
def takeover := get do
  let (log, files) ← «open» ⟨[]⟩
  let (deployed, log) ← log_rs.Log.append clone log (batch deployment 1 1#usize) 0#u64 0#u64
  let isDurable ← log_rs.Log.is_durable clone log log.position
  let (log, files) ← write log files 1000#u64
  let isDurable' ← log_rs.Log.is_durable clone log log.position
  let (log, files) ← «open» files
  let (repeated, log) ← log_rs.Log.append clone log (batch deployment 1 1#usize) 0#u64 0#u64
  let (conflict, log) ← log_rs.Log.append clone log (batch { deployment with id := 8 } 1 1#usize) 0#u64 0#u64
  ok ([deployed, repeated, conflict].map position, [isDurable, isDurable'], files.entries.map (·.1.val), viewLog id log.events.val)

#guard takeover = some ([some 3, some 3, none], [false, true], [1, 2, 4], deployment.events.zipIdx 2)

/-- Writes a batch of seven events of 1 MiB for each number of `rounds`. -/
def fill (log : log_rs.Log Value) (files : Files) : List Nat → Result (log_rs.Log Value × Files)
  | [] => ok (log, files)
  | round :: rounds => do
    let events := (List.range 7).map fun i => machine s!"{round}.{i}"
    let events := events.zipIdx.map fun (event, i) => { event with key := event.key ++ [toString (7 * round + i)] }
    let (_, log) ← log_rs.Log.append clone log (batch ⟨100 + log.position.val, 0, [], .observe "server" events, events, 0⟩ log.position.val 1048576#usize) 0#u64 0#u64
    let (log, files) ← write log files 4000000000#u64
    fill log files rounds

/-- A process compacts 70 events of 1 MiB. The first seven have been replaced, and the others fill the size of one file. -/
def compaction := get do
  let (log, files) ← «open» ⟨[]⟩
  let (log, files) ← fill log files (List.range 10 ++ [0])
  let (parts, log) ← log_rs.Log.compact clone log
  let ((names, _), _) ← log_rs.Log.impl.compacted clone log 4000000000#u64
  let parts := parts.elim [] (·.val)
  let kept := files.entries.filter (·.1 ∉ names.elements)
  let (log', files) ← «open» ⟨kept ++ parts⟩
  ok (decide (viewLog id log'.events.val = viewLog id log.events.val), log'.events.val.map (·.position.val), parts.map (·.1.val),
    files.entries.map (·.1.val))

#guard compaction = some (true, List.range' 9 70, [79, 80], [1, 79, 80, 81])

/-! ## The definitions of the theorem -/

example : Clones clone := by simp [Clones, clone]
example : ¬ Clones { clone := fun _ => ok (.data "") : core.clone.Clone Value } := fun h => nomatch h .start _ rfl

theorem vec_val {T : Type} {l : List T} (h : l.length ≤ 1000) : (vec l).val = l := by
  have : l.length ≤ Usize.max := by scalar_tac
  simp [vec, this]

example : IsBatch id (batch deployment 1 1#usize) deployment := by
  constructor
  · decide
  · decide
  · rw [batch, vec_val (by decide)]; simp [deployment, vec_val]
  · rw [batch, vec_val (by decide)]; simp [deployment, viewEvent, vec_val, deployed, start]

/-- The batch lacks an event of the transaction. -/
example : ¬ IsBatch id { batch deployment 1 1#usize with events := vec [] } deployment := fun h => by
  have := h.events; simp [vec_val, deployment] at this

def file : key_rs.Position × log_rs.File Value := (⟨1#64⟩, ⟨⟨1#64⟩, ⟨1#64⟩, vec []⟩)

example : ({ files := [file] } : State Value).IsRead ⟨[file]⟩ := by simp [State.IsRead]
example : ¬ ({ files := [file] } : State Value).IsRead ⟨[]⟩ := by simp [State.IsRead]

example : Correct id code ({} : State Value) [] := Simulates.correct .start (layout := fun _ => []) simulates_start

/-- The storage has lost the write of an acknowledged batch. -/
example (position : key_rs.Position) : ¬ Correct id code { replies := [(deployment, position)] } [] := fun h => by
  obtain ⟨_, _, there⟩ := h.replies _ (.head _)
  nomatch there

/-- A page contains an event that the history does not. -/
example : ¬ Correct id code ({ pages := [⟨5, page.log, false⟩] } : State Value) [] := fun h =>
  absurd (h.pages _ (.head _)).1 (by decide)

/-! ## `App::next` -/

deriving instance DecidableEq for app.Next

/-- `mail`, loaded under the configuration at position 1. -/
def loaded : Protocol.Loaded := ⟨"mail", (mail "mail 1").2, 1⟩
def mail1 : app.App := {
  key := vec ["configuration"], configuration := 1#u64
  handlers := vec [⟨vec ["order"], vec ["handled", "mail", "order"], vec ["failed", "mail", "order"]⟩] }

/-- The events as `next` receives them. -/
def slice (events : Log) : Slice app.Event :=
  (vec (events.map fun event => ⟨vec event.1.key, ⟨BitVec.ofNat _ event.2⟩, (positionOf event).map (⟨BitVec.ofNat _ ·⟩)⟩)).deref

/-- Order 17 is at position 4. -/
def ordered : History := opened ++ [⟨4, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩]
def order : Log := [(set ["order", "17"] "apple", 4)]
def next (history : History) (events : Log) (read : U64) := get (app.App.next mail1 (slice (stateOf loaded history.log)) (slice events) read)

#guard next ordered [] 0#u64 = some (.Read 2#u64)
#guard next ordered order 5#u64 = some (.Call 0#usize 0#usize)
#guard next (ordered ++ [⟨6, .call "mail" none, [handled "mail" "order" 4]⟩]) order 5#u64 = some (.Read 5#u64)
#guard next (ordered ++ [⟨6, .call "mail" none, [set ["failed", "mail", "order"] "no stock"]⟩]) order 5#u64 = some .End
#guard next (ordered ++ [⟨6, .deploy two, [deployed two]⟩]) order 5#u64 = some .End
#guard (get (app.App.prefixes mail1)).map (·.val.map (·.val)) = some [["configuration"], ["handled", "mail", "order"], ["failed", "mail", "order"], ["order"]]

/-! ## The definitions of the theorems about apps -/

example : IsApp mail1 loaded := by
  constructor
  · simp [mail1, vec_val]
  · rfl
  · simp [mail1, loaded, mail, vec_val, received]
example : ¬ IsApp mail1 { loaded with configuration := 2 } := fun h => nomatch h.configuration

/-- What a host has read: every event up to position 5. -/
def orders : Protocol.Page := ⟨5, ordered.log, true⟩
def host (page : Protocol.Page) : Prop := page ∈ [orders]

theorem host_shows (page : Protocol.Page) (member : host page) : page.Shows ordered ordered := by
  cases List.mem_singleton.1 member
  exact ⟨by decide, by decide, fun _ => ⟨by rw [show Protocol.upto orders.position ordered.log = orders.log by decide]; exact Protocol.keeps_refl _,
    by unfold Protocol.Between; decide⟩⟩

theorem host_consistent : Protocol.Consistent code host := ⟨ordered, ordered, by decide, List.prefix_refl _, host_shows⟩

/-- Two pages have different events at position 1. -/
example : ¬ Protocol.Consistent code (· ∈ [⟨1, [(deployed one, 1)], false⟩, ⟨1, [(deployed two, 1)], false⟩]) := by
  rintro ⟨history, _, valid, _, shows⟩
  have a : (deployed one, 1) ∈ history.log := by
    have member := List.mem_singleton_self (deployed one, 1)
    rw [show [(deployed one, 1)] = _ from (shows _ (.head _)).1] at member; exact (Protocol.mem_upto.1 (List.mem_filter.1 member).1).1
  have b : (deployed two, 1) ∈ history.log := by
    have member := List.mem_singleton_self (deployed two, 1)
    rw [show [(deployed two, 1)] = _ from (shows _ (.tail _ (.head _))).1] at member; exact (Protocol.mem_upto.1 (List.mem_filter.1 member).1).1
  exact absurd (position_unique (sorted valid) a b) (by decide)

theorem host_loaded : loaded.From host := ⟨orders, one, .head _, by decide, by decide⟩
example : ¬ Protocol.Loaded.From { loaded with configuration := 2 } host := by
  rintro ⟨_, c, member, inside, _⟩
  cases List.mem_singleton.1 member
  have : ∀ event ∈ orders.log, event.2 = 2 → event.1.key ≠ ["configuration"] := by decide
  exact this _ inside rfl rfl

example : loaded.IsCurrent ordered.log := ⟨by decide, by decide⟩
/-- The app has failed. -/
example : ¬ loaded.IsCurrent (History.log (ordered ++ [⟨6, .call "mail" none, [set ["failed", "mail", "order"] "no stock"]⟩])) :=
  fun h => absurd (h.2 ["order"] (.head _)) (by decide)

theorem waits : loaded.Waits ordered.log [] 0 2 := ⟨⟨by decide, by decide⟩, by decide, fun type handles => by
  cases List.mem_singleton.1 handles; exact ⟨2, by decide, by decide⟩, by decide⟩
/-- The app has not handled the order that the host has read. -/
theorem waits_not (after : Nat) : ¬ loaded.Waits ordered.log order 5 after := fun h => absurd h.ended (by decide)

/-- The host reads the state, and then the events after position 2. -/
theorem host_reads : Protocol.Reads host (reads loaded) (loaded.Waits · · · ·) orders order 5 := by
  have := Protocol.Reads.events (pages := host) (keeps := reads loaded) (waits := (loaded.Waits · · · ·)) orders orders [] 0 2 (.start orders (List.mem_singleton_self _) rfl) waits (List.mem_singleton_self _) (by decide)
  rwa [show (orders.log.filter fun event => 2 < event.2 ∧ reads loaded event.1.key) = order by decide] at this

/-- The host has read up to position 5, but does not have the order. -/
example : ¬ Protocol.Reads host (reads loaded) (loaded.Waits · · · ·) orders [] 5 := by
  intro h
  rcases h.next host_consistent (fun _ _ _ _ _ h => h) (fun _ => reads_received) ⟨by decide, by decide⟩ with ⟨_, h⟩ | ⟨page, received, same, h⟩
  · cases h
  have ⟨equal, old, _⟩ := received.shows (code := code) (by decide) host_shows
  have none : 4 ∉ page.expired := fun expired => (old (set ["order", "17"] "apple", 4) (by decide) expired).2 (by decide)
  have there : (set ["order", "17"] "apple", 4) ∈ page.log := by
    rw [equal, same]; exact List.mem_filter.2 ⟨by decide, by simpa using none⟩
  exact absurd (Protocol.next_eq_none.1 h _ there ["order"] (.head _) (by decide) 2 (by decide) fun expired => absurd expired none) (by decide)

/-- `mail` handles the order, and requests an email. -/
def mailed : Protocol.Batch := ⟨9, 5, loaded.states, .call "mail" none [], [handled "mail" "order" 4, set ["request", "mail", "resend", "17"] "thank you"], 5⟩

example : loaded.Calls code host orders ["order"] (set ["order", "17"] "apple") 4 mailed orders.log.value where
  after := rfl
  last := by decide
  states := List.Subset.refl _
  fromPages := fun _ _ => ⟨orders, .head _, by decide, rfl⟩
  reads := fun _ _ => rfl
  may := by rintro _ ⟨⟩; decide
  events := by decide

/-- The batch does not contain the position of the order. -/
example (value : Key → Option Value) : ¬ loaded.Calls code host orders ["order"] (set ["order", "17"] "apple") 4
    { mailed with events := [set ["request", "mail", "resend", "17"] "thank you"] } value := fun h => by
  have := h.events
  have := congrArg (·.map (·.key)) this
  simp [Protocol.Loaded.publishes, Examples.code, loaded, mail, Examples.set] at this

/-- A batch without events does not come from an app that handles an event. -/
example : ¬ Protocol.Batch.FromApp code host { mailed with events := [] } := fun h => by
  obtain ⟨_, _, _, computed⟩ := h (.inl rfl)
  obtain ⟨_, _, _, h⟩ := computed.isEmpty rfl
  cases h

/-! ## Limits

A log whose numbers are too large, or one that no process has, is an example of a call that does not return. -/

def empty : log_rs.Log Value :=
  { events := .new _, current := ⟨[]⟩, blobs := ⟨[]⟩, position := 1#u64, durable := 1#u64, compacted_to := 0#u64, pending := 0#usize, ready_at := 0#u64
    write_at := 0#u64, look_at := 0#u64, write := none, files := ⟨[]⟩, written := 0#usize, compacted := 0#usize, compaction := none, is_replaced := false }

example : IsOk (ok 1) := ⟨1, rfl⟩
theorem panics {T : Type} : ¬ IsOk (fail .panic : Result T) := fun ⟨_, h⟩ => by simp at h

example : ClonesOk clone := fun a => ⟨a, rfl⟩
example : ¬ ClonesOk (T := Value) { clone := fun _ => fail .panic } := fun h => panics (h (.data ""))

theorem empty_fits : Fits empty [] := by
  have := usize_max
  exact ⟨by decide, show 0 < Usize.max by omega, show 0 + 0 + 0 + 0 + 2 ^ 27 ≤ Usize.max by omega⟩
/-- The next position is the last `u64`. -/
example : ¬ Fits { empty with position := 18446744073709551614#u64 } [] := fun h => absurd h.positions (by decide)
/-- The size of an event is the largest `usize`. -/
example (event : log_rs.Event Value) (large : event.size.val = Usize.max) : ¬ Fits empty [event] := fun h => by
  have := h.bytes; simp only [batchBytes, List.map_cons, List.sum_cons, large] at this; omega

example : FilesFit (V := Value) [(1#u64, { first := 1#u64, last := 1#u64, events := .new _ })] := by
  have := usize_max
  refine ⟨fun file member => ?_, show 0 + 0 < Usize.max by omega, show 0 + 2 ^ 16 + 0 ≤ Usize.max by omega⟩
  cases List.mem_singleton.1 member; exact ⟨by decide, by decide⟩
example : ¬ FilesFit (V := Value) [(1#u64, { first := 1#u64, last := 18446744073709551615#u64, events := .new _ })] := fun h =>
  absurd (h.positions _ (.head _)).2 (by decide)

example : LogReturns clone empty := logReturns (value := id) (fun _ _ h => (Result.ok_injective h).symm) (fun a => ⟨a, rfl⟩) .nil
  (by simp [IsIndex, Ascending, viewLog, Log.current, empty]) (by decide) (by simp [empty]) (Nat.zero_le _) nofun nofun
/-- The size of the write is larger than that of the events that are not durable. No process has such a log. -/
example : ¬ LogReturns clone { empty with write := some (1#u64, 1#usize) } := fun h => by
  obtain ⟨log, h⟩ := h.created ⟨by decide, empty_fits.events, empty_fits.bytes⟩
  simp only [log_rs.Log.created, core.option.Option.take, uncurry_apply_pair, bind_ok_iff, Prod.exists] at h
  obtain ⟨_, _, _, _, _, _, less, _⟩ := h
  exact absurd (sub_ok less).1 (by decide)

end Locket.Code.Example
