import Locket.Code.Represents

/-!
# `append`

It orders the batch as the protocol does, returns the position of one that is there, or changes nothing.
-/

namespace Locket.Code

open Aeneas Aeneas.Std Result locket
open Protocol (Ordered historyOf batchesOf upto Keeps endOf)

variable {V : Type} {value : V → Value} {clone : core.clone.Clone V} {log log' : log_rs.Log V} {process : Protocol.Process}
  {known : List Ordered}

/-- The events after a position, as the code selects them. -/
theorem later_ok {position : key_rs.Position} {s : Slice (log_rs.Ordered V)} {i : Std.Usize} (sorted : IsSorted log.events.val)
    (index : log_rs.Log.following_index log position = ok i)
    (h : alloc.vec.Vec.index (core.slice.index.SliceIndexRangeFromUsizeSlice (log_rs.Ordered V)) log.events { start := i } = ok s) :
    s.val = log.events.val.filter (position.val < ·.position.val) := by
  rw [(range_ok h).2, (following_index_ok index sorted).2]

/-- A batch with the id of an event is found by the position of one of its events. -/
theorem appended_ok {iter : core.slice.iter.Iter (log_rs.Ordered V)} {id : Std.U128} {result : Option key_rs.Position}
    (h : log_rs.Log.append_loop0 iter id none = ok result) :
    ∀ position, result = some position → ∃ event ∈ rest iter, event.batch = id ∧ event.position = position := by
  refine loop_rule h (fun (iter', appended) => (∀ event ∈ rest iter', event ∈ rest iter) ∧
      ∀ position, appended = some position → ∃ event ∈ rest iter, event.batch = id ∧ event.position = position)
    (fun result => ∀ position, result = some position → ∃ event ∈ rest iter, event.batch = id ∧ event.position = position)
    (fun s => (rest s.1).length) ⟨fun _ h => h, nofun⟩ fun (iter', appended) x ⟨sub, found⟩ step => ?_
  simp only [log_rs.Log.append_loop0.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_ok called
  cases remaining : rest iter' with
  | nil =>
    rw [remaining] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    subst step; exact found
  | cons event l =>
    rw [remaining] at head tail; subst head
    have there := sub event (by simp [remaining])
    have sub : ∀ e ∈ rest next, e ∈ rest iter := fun e member => sub e (by rw [remaining]; rw [tail] at member; simp_all)
    simp only [List.head?_cons] at step
    split at step <;> simp only [ok.injEq] at step <;> subst step <;> refine ⟨⟨sub, ?_⟩, by simp [tail]⟩
    · rename_i same; rintro _ ⟨rfl⟩; exact ⟨event, there, same, rfl⟩
    · exact found

theorem conflicts_ok {batch : log_rs.Batch V} {batch' : Protocol.Batch} {result : Bool} (same : IsBatch value batch batch')
    (sorted : IsSorted log.events.val) (h : log_rs.Log.conflicts clone log batch = ok result) :
    result = true ↔ ∃ event ∈ viewLog value log.events.val, batch'.after < event.2 ∧ batch'.Conflicts event.1.key := by
  simp only [log_rs.Log.conflicts, bind_ok_iff] at h
  obtain ⟨i, index, s, range, iter, started, h⟩ := h
  have conflict : ∀ event : log_rs.Ordered V, batch'.Conflicts event.event.key.val ↔
      (∃ p ∈ (alloc.vec.Vec.deref batch.reads).val, p.val <+: event.event.key.val) ∨
        ∃ e ∈ batch.events.val, e.key.val = event.event.key.val := by
    intro event
    rw [deref_ok]
    simp only [Protocol.Batch.Conflicts, Protocol.Batch.hasRead, ← same.reads, ← same.events, List.mem_map, exists_exists_and_eq_and,
      viewEvent]
  refine (any_ok (fun event => batch'.Conflicts event.event.key.val) (fun iter r empty h => ?_) (fun iter r a l remaining h => ?_) h).trans ?_
  · simp only [log_rs.Log.conflicts_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at h
    obtain ⟨o, iter', next, h⟩ := h
    have ⟨head, tail⟩ := next_ok next
    rw [empty] at head; subst head; simpa using h.symm
  · simp only [log_rs.Log.conflicts_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at h
    obtain ⟨o, iter', next, h⟩ := h
    have ⟨head, tail⟩ := next_ok next
    rw [remaining] at head tail; subst head
    simp only [List.head?_cons, bind_ok_iff] at h
    obtain ⟨b, starts, h⟩ := h
    have starts := starts_with_any_ok starts
    rw [conflict]
    cases b with
    | true => simp only [ite_true, ok.injEq] at h; exact .inl ⟨.inl (starts.1 rfl), h.symm⟩
    | false =>
      simp only [Bool.false_eq_true, ite_false, bind_ok_iff] at h
      obtain ⟨b, published, h⟩ := h
      have published := publishes_ok published
      have none := mt starts.2 Bool.false_ne_true
      cases b with
      | true => simp only [ite_true, ok.injEq] at h; exact .inl ⟨.inr (published.1 rfl), h.symm⟩
      | false =>
        simp only [Bool.false_eq_true, ite_false, ok.injEq] at h
        exact .inr ⟨not_or.2 ⟨none, mt published.2 Bool.false_ne_true⟩, iter', h.symm, tail⟩
  · rw [iter_ok started, later_ok sorted index range]
    simp only [viewLog, List.mem_map, List.mem_filter, decide_eq_true_eq, exists_exists_and_eq_and, view, viewEvent, ← same.after, and_assoc]

/-- The events of a batch follow those of the log. -/
theorem append_events_ok {iter : alloc.vec.into_iter.IntoIter (log_rs.Event V)} {id : Std.U128} {time : Std.U64}
    (h : log_rs.Log.append_loop1 iter log id time = ok log') :
    ∃ events current position new, log' = { log with events, current, position } ∧
      position.val = log.position.val + (alloc.vec.Vec.val iter).length ∧ events.val = log.events.val ++ new ∧
      new.map (tag value) = (((alloc.vec.Vec.val iter).map (viewEvent value)).zipIdx (log.position.val + 1)).map (·, id.val) ∧
      new.map (·.event) = alloc.vec.Vec.val iter ∧
      ∀ view, IsIndex log.current.entries view → IsIndex current.entries (view ++ viewLog value new) := by
  let P : alloc.vec.into_iter.IntoIter (log_rs.Event V) × log_rs.Log V → Prop := fun (iter', log') =>
    ∃ done, alloc.vec.Vec.val iter = done ++ alloc.vec.Vec.val iter' ∧
      ∃ events current position new, log' = { log with events, current, position } ∧
      position.val = log.position.val + done.length ∧ events.val = log.events.val ++ new ∧
      new.map (tag value) = ((done.map (viewEvent value)).zipIdx (log.position.val + 1)).map (·, id.val) ∧
      new.map (·.event) = done ∧
      ∀ view, IsIndex log.current.entries view → IsIndex current.entries (view ++ viewLog value new)
  suffices ∃ iter', alloc.vec.Vec.val iter' = [] ∧ P (iter', log') by
    obtain ⟨iter', empty, done, split, rest⟩ := this
    rw [empty, List.append_nil] at split
    rwa [split]
  refine loop_rule h P (fun log' => ∃ iter', alloc.vec.Vec.val iter' = [] ∧ P (iter', log')) (fun s => (alloc.vec.Vec.val s.1).length)
    ⟨[], rfl, log.events, log.current, log.position, [], rfl, rfl, by simp, rfl, rfl, by simp [viewLog]⟩ ?_
  rintro ⟨iter', log₁⟩ x ⟨done, split, events, current, position, new, rfl, place, same, tags, all, index⟩ step
  simp only [log_rs.Log.append_loop1.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_owned_ok called
  cases remaining : alloc.vec.Vec.val iter' with
  | nil =>
    rw [remaining] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step
    subst step
    exact ⟨iter', remaining, done, split, events, current, position, new, rfl, place, same, tags, all, index⟩
  | cons event l =>
    rw [remaining] at head tail split; subst head
    simp only [List.head?_cons, bind_ok_iff] at step
    obtain ⟨position', added, log₂, pushed, step⟩ := step
    simp only [ok.injEq] at step
    subst step
    have added := next_position_ok added
    obtain ⟨events', current', rfl, same', index'⟩ := push_event_ok (value := value) pushed
    refine ⟨⟨done ++ [event], by simp [split, tail], events', current', position', new ++ [_], rfl, by simp [added, place]; omega,
      by rw [same', same, List.append_assoc], ?_, by simp [all], fun view h => ?_⟩, by simp [tail]⟩
    · rw [List.map_append, tags, List.map_append, List.zipIdx_append, List.map_append]
      simp [tag, view, viewEvent, added, place]; omega
    · have := index' _ (index view h)
      simpa [viewLog] using this

theorem size_ok {batch : log_rs.Batch V} {size : Std.Usize} (h : log_rs.Log.size clone log batch = ok (.Ok size)) :
    size.val = (batch.events.val.map (·.size.val)).sum := by
  simp only [log_rs.Log.size, bind_ok_iff] at h
  obtain ⟨iter, started, h⟩ := h
  rw [← iter_vec_ok started]
  refine loop_rule h (fun (iter', size) => size.val + ((rest iter').map (·.size.val)).sum = ((rest iter).map (·.size.val)).sum)
    (fun result => ∀ size, result = .Ok size → size.val = ((rest iter).map (·.size.val)).sum) (fun s => (rest s.1).length) (by simp)
    (fun (iter', size) x same step => ?_) size rfl
  simp only [log_rs.Log.size_loop.body, bind_ok_iff, Prod.exists, uncurry_apply_pair] at step
  obtain ⟨o, next, called, step⟩ := step
  have ⟨head, tail⟩ := next_ok called
  cases remaining : rest iter' with
  | nil =>
    rw [remaining] at head; subst head
    simp only [List.head?_nil, ok.injEq] at step; subst step
    rintro _ ⟨rfl⟩
    simpa [remaining] using same
  | cons event l =>
    rw [remaining] at head tail; subst head
    simp only [remaining, List.map_cons, List.sum_cons] at same
    simp only [List.head?_cons, bind_ok_iff] at step
    obtain ⟨size', added, _, _, step⟩ := step
    have added := add_ok added
    split at step
    · simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨_, _, rfl⟩ := step; exact nofun
    simp only [bind_ok_iff] at step
    obtain ⟨_, _, step⟩ := step
    split at step
    · simp only [bind_ok_iff, ok.injEq] at step
      obtain ⟨_, _, rfl⟩ := step; exact nofun
    simp only [bind_ok_iff] at step
    obtain ⟨o, _, step⟩ := step
    cases o with
    | none =>
      simp only [ok.injEq] at step; subst step
      refine ⟨?_, by simp [tail]⟩
      simp only [tail, List.tail_cons]; omega
    | some => simp only [ok.injEq] at step; subst step; exact nofun

theorem append_ok {batch : log_rs.Batch V} {batch' : Protocol.Batch} {time now : Std.U64} {result}
    (rep : Represents value known log process) (sorted : process.events.Sorted)
    (write : ∀ file, process.write = some file → file.batches.length ≤ process.pending.length) (durable : process.durable ≤ process.position)
    (written : ∀ file, process.write = some file → file.last ≤ process.position)
    (follows : Protocol.Follows process.durable process.pending)
    (same : IsBatch value batch batch') (ids : ∀ o ∈ known ++ process.pending, o.batch.id = batch'.id → o.batch = batch')
    (h : log_rs.Log.append clone log batch time now = ok (result, log')) :
    (∃ r, result = .Err r ∧ log' = log) ∨
    (∃ position o, result = .Ok position ∧ log' = log ∧ o.batch = batch' ∧ ∃ event ∈ (historyOf [o]).log, event.2 = position.val ∧
      (o ∈ process.pending ∨ o ∈ known ∧ event ∈ process.log)) ∨
    (result = .Ok log'.position ∧ process.accepts batch' ∧ Represents value known log' (process.append batch') ∧ log'.is_replaced = log.is_replaced) := by
  have sorted' := rep.sorted sorted
  simp only [log_rs.Log.append, bind_ok_iff] at h
  obtain ⟨i, index, later, range, iter, started, appended, found, h⟩ := h
  have found := appended_ok found
  rw [iter_ok started, later_ok sorted' index range] at found
  cases appended with
  | some position =>
    simp only [ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    obtain ⟨event, member, id, rfl⟩ := found position rfl
    have member := (List.mem_filter.1 member).1
    have ids' : ∀ o ∈ known ++ process.pending, (tag value event).2 = o.batch.id → o.batch = batch' := fun o held id' =>
      ids o held (by rw [← id', ← same.id, ← id]; rfl)
    by_cases later : process.durable < event.position.val
    · have : tag value event ∈ tags process.pending := by
        rw [← rep.pending]; exact List.mem_map_of_mem (List.mem_filter.2 ⟨member, by simpa using later⟩)
      obtain ⟨o, held, there, id'⟩ := mem_tags.1 this
      exact .inr (.inl ⟨_, o, rfl, rfl, ids' o (by simp [held]) id', _, there, rfl, .inl held⟩)
    · obtain ⟨o, held, there, id'⟩ := mem_tags.1 (rep.known event member)
      refine .inr (.inl ⟨_, o, rfl, rfl, ids' o held id', _, there, rfl, ?_⟩)
      have inside : view value event ∈ process.events := by rw [← rep.events]; exact List.mem_map_of_mem member
      rcases List.mem_append.1 held with held | held
      · refine .inr ⟨held, (List.mem_append.1 inside).resolve_right fun pending => later ?_⟩
        obtain ⟨o', held', less, _⟩ := Protocol.mem_events pending
        have := ((Protocol.follows_bounds follows).2 o' held').1
        simp only [view] at less; omega
      · exact .inl held
  | none =>
    simp only [bind_ok_iff] at h
    obtain ⟨before, compared, h⟩ := h
    have before := position_compares.1 compared
    split at h
    · simp only [ok.injEq, Prod.mk.injEq] at h; exact .inl ⟨_, h.1.symm, h.2.symm⟩
    rename_i recent
    simp only [bind_ok_iff] at h
    obtain ⟨conflict, conflicts, h⟩ := h
    have conflicts := conflicts_ok same sorted' conflicts
    split at h
    · simp only [ok.injEq, Prod.mk.injEq] at h; exact .inl ⟨_, h.1.symm, h.2.symm⟩
    rename_i free
    simp only [bind_ok_iff] at h
    obtain ⟨size, sized, flow, branch, h⟩ := h
    cases flow with
    | Break residual =>
      simp only [bind_ok_iff, ok.injEq, Prod.mk.injEq] at h
      obtain ⟨r, converted, rfl, rfl⟩ := h
      cases residual with
      | Ok never => cases never
      | Err rejection =>
        simp only [core.result.Result.Insts.CoreOpsTry_traitFromResidualResult.from_residual, bind_tc_eq, bind_ok_iff, ok.injEq] at converted
        obtain ⟨_, _, converted⟩ := converted
        exact .inl ⟨_, converted.symm, rfl⟩
    | Continue size =>
      simp only [bind_ok_iff, lift, ok.injEq, Prod.mk.injEq, alloc.vec.IntoIteratorVec.into_iter] at h
      obtain ⟨isDurable, _, readyAt, _, pending, more, _, rfl, _, whole, log₁, appended, rfl, rfl⟩ := h
      have more := add_ok more
      have branch : size.val = (batch.events.val.map (·.size.val)).sum := by
        cases r : (‹core.result.Result Std.Usize log_rs.Rejection›) with
        | Ok n =>
          subst r
          simp only [core.result.Result.Insts.CoreOpsTry.branch, ok.injEq, core.ops.control_flow.ControlFlow.Continue.injEq] at branch
          subst branch; exact size_ok sized
        | Err e => subst r; simp [core.result.Result.Insts.CoreOpsTry.branch] at branch
      cases Result.ok_injective whole
      refine .inr (.inr ⟨rfl, ⟨?_, fun event member less conflict => ?_⟩, ?_⟩)
      · rw [← rep.compacted, ← same.after]
        rw [before] at recent; simpa using recent
      · exact free (conflicts.2 ⟨event, rep.events ▸ member, less, conflict⟩)
      obtain ⟨events, current, position, new, rfl, place, equal, new', all, index'⟩ := append_events_ok (value := value) appended
      have fresh : new.map (tag value) = tags [⟨process.position + 1, batch'⟩] := by
        rw [new']
        change ((batch.events.val.map (viewEvent value)).zipIdx (log.position.val + 1)).map (·, batch.id.val) = _
        rw [same.events, same.id, rep.position]; simp [tags]
      have view := viewLog_tags value fresh
      have pending' : tags (process.append batch').pending = tags process.pending ++ tags [⟨process.position + 1, batch'⟩] := by
        simp only [Protocol.Process.append]
        split
        · rename_i empty; simp [tags, empty]
        · rw [tags_append]
      have events' : (process.append batch').events = process.events ++ (historyOf [⟨process.position + 1, batch'⟩]).log := by
        rw [Protocol.Process.events, Protocol.Process.events, ← tags_view (process.append batch').pending, pending', List.map_append, tags_view, tags_view,
          List.append_assoc]; rfl
      have later : ∀ event ∈ new, process.position < event.position.val := fun event member => by
        have := List.mem_map_of_mem (f := tag value) member
        rw [fresh, mem_tags] at this
        obtain ⟨o, held, there, _⟩ := this
        cases List.mem_singleton.1 held
        exact (Protocol.mem_ordered there).1
      refine ⟨?_, rfl⟩
      constructor
      · rw [events', ← view, ← rep.events]; simp [viewLog, equal]
      · dsimp only
        rw [equal, List.filter_append, List.map_append, pending', ← fresh]
        refine congrArg₂ _ rep.pending (congrArg _ ?_)
        rw [List.filter_eq_self]
        intro event member
        have := later event member
        simp only [decide_eq_true_eq]; exact Nat.lt_of_le_of_lt durable this
      · dsimp only
        intro event member
        rw [tags_append, pending', List.mem_append, List.mem_append]
        rw [equal, List.mem_append] at member
        rcases member with member | member
        · have := rep.known event member
          rw [tags_append, List.mem_append] at this
          exact this.imp_right .inl
        · exact .inr (.inr (fresh ▸ List.mem_map_of_mem member))
      · rw [events', ← view]; exact index' _ rep.current
      · change position.val = process.position + batch'.events.length
        rw [place, rep.position, ← same.events, List.length_map]
      · have last := rep.last
        have grown : (after (process.append batch')).1 = (after process).1 ∧ (after (process.append batch')).2 =
            (after process).2 ++ if batch'.events = [] then [] else [⟨process.position + 1, batch'⟩] := by
          unfold after Protocol.Process.append
          dsimp only
          split
          · simp only [true_and]; split <;> simp
          · rename_i file write'
            have := write file write'
            simp only [true_and]
            split
            · simp
            · rw [List.drop_append_of_le_length this]
        rw [grown.1, grown.2, Protocol.endOf_append, ← last]
        change process.position + batch'.events.length = _
        split
        · rename_i empty; simp [empty, endOf]
        · simp [endOf, Ordered.last]
      · exact rep.durable
      · exact rep.compacted
      · exact rep.names
      · exact rep.write
      · exact rep.reserved
      · change pending.val = bytes (events.val.filter (process.durable < ·.position.val))
        rw [equal, List.filter_append, bytes_append, ← rep.unwritten, (List.filter_eq_self (l := new)).2, more, branch, ← all]
        · simp [bytes]; rfl
        · intro event member; have := later event member; simp only [decide_eq_true_eq]; omega
      · intro last size' write'
        change size'.val = bytes (events.val.filter fun event => process.durable < event.position.val ∧ event.position.val ≤ last.val)
        rw [equal, List.filter_append, (List.filter_eq_nil_iff (l := new)).2, List.append_nil]
        · exact rep.written _ _ write'
        · intro event member
          have := later event member
          have same := rep.write
          change log.write = _ at write'
          rw [write'] at same
          cases other : process.write with
          | none => simp [other] at same
          | some file =>
            have := written file other
            simp only [other, Option.map_some, Option.some.injEq] at same
            simp only [decide_eq_true_eq]; omega

end Locket.Code
