import Locket.Code.Refines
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

end Locket.Code.Example
