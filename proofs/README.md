# Proofs

Statements about Locket in [Lean](https://lean-lang.org), checked by its kernel.

## Layers

The design is a refinement in three layers: whatever a layer does, the one above it permits. Both refinements are proved by forward simulation.

| Layer | Files | Contents |
|---|---|---|
| Specification | `Locket/Spec.lean` | the histories that are valid |
| Protocol | `Locket/Protocol.lean` | processes that open the log, the storage, batches, lost messages, crashes, takeover, compaction, expiry |
| Code | `Locket/Code/` | processes that call the functions of `crates/protocol`, translated by [Charon](https://github.com/AeneasVerif/charon) and [Aeneas](https://github.com/AeneasVerif/aeneas) |

`Locket/Host.lean` specifies a host, which does not trust the log. `Locket/Examples.lean` contains short histories, each with the verdict of the specification. Read these first. `Locket/Run.lean` contains a run of the protocol with a takeover and a compaction, and shows for several of its rules a history that is invalid without them. `Locket/Code/System.lean` states what the callers of the code and the storage do. `Locket/App.lean` states what a host does that runs an app, and `Locket/Code/App.lean` connects it with `app.rs`. `Locket/Code/Returns.lean` has the rules for a call that returns. `Locket/Code/Example.lean` evaluates the translated functions in a takeover, a compaction and a call.

## What is proved

Of every valid history (`Locket/Consequences.lean`):

- `numbered`: the configurations have the numbers 1, 2, 3 and so on.
- `handled_increases`: an app handles each event of a type at most once, in the order of the log.
- `answered_once`: a request has at most one answer.
- `request_kept`: a request stays current until it is answered, an app publishes its key again, or a new configuration has no app that may publish it.

Of every run of the protocol, with any number of processes (`Locket/Refinement.lean`):

- `refines`: the history of all durable batches is valid at any time, and a step leaves it as it is or adds entries at its end. So the statements above hold of it. The history also contains the events that have expired.
- `readable`: the files in the storage are enough at any time, also during a compaction. A process that opens the log finds the current event of every key, and no value of a key that has been removed.
- `durable`: an acknowledged batch with events stays in the history at the position that was acknowledged. For one without events, the transaction publishes nothing after the history up to that position. A page of the current state that a host has received has the current event of every key at its position. A page of the events after a position lacks only events that are not current.

Of every run of the functions of `log.rs`, with any number of processes (`Locket/Code/Refines.lean`):

- `implements`: a history belongs to each state, and each step leaves it as it is or adds entries at its end. The history is valid. Every page that a host has received, and every position for which `is_durable` has returned `true` to the caller of a batch, has the properties that `durable` states. If `open` returns for the files in the storage, it returns a log, and not the error that a position is missing. This log has the current event of every key, and no value of a key that has been removed.
- `current_ok` and `following_ok` (`Locket/Code/Read.lean`): `current` returns exactly the current events with one of the prefixes. `following` returns exactly the events with one of them after the given position and up to the position of the page.

- `log_returns` (`Locket/Code/LogReturns.lean`): every call on the log of a process returns, without a panic, an overflow or an endless loop, as long as the limits below hold. So do `next` and `open` for the files in the storage.

The proof covers `next`, `opening`, `open`, `append`, `poll`, `created`, `exists`, `compact`, `compacted`, `is_durable`, `current` and `following`, with all functions that they call. `log_returns` also covers `has_room` and `stored`.

| Limit (`Fits`, `FilesFit`) | In practice |
|---|---|
| Positions are smaller than 2⁶³. | 292,000 years at a million events per second |
| `now` is smaller than 2⁶³. | the year 292 million |
| There are fewer than 2⁶⁴ − 1 events, and their sizes, those of the files that the next compaction replaces, and those of the batch are together at most 2⁶⁴ − 2²⁷ bytes. `open` counts 64 KiB more for each file. | 16 EiB; the events are in the memory |

No input from outside the storage reaches a limit in less time or with less memory: the log assigns the positions, `crates/log` computes the size of an event from its encoding, and `now` is the time of the storage, continued by a monotonic clock. The time of a host is `time`, for which there is no limit. A build without overflow checks does not panic beyond a limit, but computes a wrong number.

An app that has not handled an event within 30 days after another one has replaced it does not receive it. The transaction `call` names these events, and the specification permits this only for events that are not current.

Of `App::next` in `crates/protocol/src/app.rs`, for a host that follows its documentation (`Locket/Code/App.lean`). Its pages can be from several processes:

- `next_call`: if `next` returns `Call`, the batch that the documentation describes is one of the transaction `call`, with the first event that the app has not handled. So everything above holds of a history with such batches. By `handled_increases`, several hosts that run the same app handle an event at most once.
- `next_read`: if `next` returns `Read`, the app has handled every event up to the position that the host has read, except those that have expired. The next read begins at this position or later.
- `next_end`: `next` returns `End` only if the app has no handler, another configuration is current, or a call has failed.
- `state_keys` and `prefixes_keys`: `state` returns the keys of the configuration, of the positions and of the failures. `prefixes` returns these and the prefixes of the events.
- `isOk_app_next`: `next` returns for all arguments, without a panic or an overflow. `isOk_state` and `isOk_prefixes`: the other two do so for an app with fewer than 6·10¹⁸ types (`HandlersFit`), more than a memory can contain.
- `pages_consistent`: the pages that hosts have received show one valid history. The pages of a process do so unless another process has taken over the log. Then the batches of its apps do not become durable.

Of every host, whatever it receives (`Locket/Host.lean`):

- `runs_signed`: it runs only systems that a signed configuration contains for it.
- `installs_increase`: it installs systems in the order of their numbers, and one for each number. If a system does not start, an earlier one runs again.

Of `switch::next` in `crates/protocol/src/switch.rs`, for every `Machine` (`Locket/Code/Switch.lean`):

- `next_eq`: it returns, without a panic.
- `next_ends`: if no switch is running, nothing was tried and every step succeeds, the host comes to the expected outcome in at most three steps.
- `next_ends_always`: if no switch is running, the host comes to an outcome in at most three steps, whatever was tried and whether or not `Boot` and `Switch` have an effect. `Copy` and `Reboot` are assumed to succeed.
- `next_switched`: the outcome is `Switched` exactly if the wanted system runs and the next boot starts it.
- `next_once`: `Boot` and `Switch` are not repeated.
- `next_reboot`: a reboot is requested only while nobody is logged in, no switch is running, and the next boot starts the wanted system.
- `next_waits`: nothing is done while a switch is running.

## What is not proved

- That the callers in `crates/log`, the encoding of the files and the rest of the implementation do what `Locket/Code/System.lean` states. Tests check this.
- That an event is kept for 30 days: the protocol has no time, so an event that is not current can expire at once.
- That a blob is kept while an event references it, and that `append` returns the right error. The protocol has no blobs.
- When `poll` writes, looks or compacts, and the sizes of the files. How long a call takes, and that there is enough memory for it.
- That a request is performed.
- That `Copy` and `Reboot` are not repeated without an effect: `next` requests them whatever was tried.
- That a `Machine` describes the host correctly, and that the caller of `next` performs the step that it returns.
- That a host acts as `Host.act` does.
- Anything about the storage, BLAKE3 or NixOS.
- That `crates/runtime` does what `Locket/App.lean` states. Tests check this.
- Progress: an event that is never handled does not make a history invalid, and a run of the protocol can stop at any step.

The protocol has no limits on sizes. The specification has no time, author, blob, secret, shape or version of a type or successor of a commit, and does not contain the response to a web request. A web request that publishes nothing is a transaction without events.

## Assumptions

- A component is a function of its input and the current values that it reads (wasmtime).
- The storage creates a file of a write only if its name does not exist, keeps each file until it is deleted, and lists every file that it has. A process that opens the log reads the files as they are at one moment, after its own file was created.
- Two batches have different ids, which are random numbers of 128 bits.
- A batch names every value that its transaction has read (`Batch.Computed`).
- A caller uses the current state, and the reply to a batch without events, only if its position is not before one that the caller has received.
- A host that runs an app (`Reads` and `Loaded.Calls` in `Locket/App.lean`):
  - It has loaded the app from a configuration that it has received, with a handler for each type. The prefix of `answer` and `output` ends with the name of the app.
  - `state` contains the current events of one page with the keys that `App::state` returns. The position of a page is not before that of an earlier one.
  - `events` are those of the page that answers the last `Read`, with the prefixes that `App::prefixes` returns. `read` is the position of this page. Before the first one, there are no events, and `read` is 0.
  - The batch of a call is computed from the position of `state`. It names the keys of the state and everything that the component has read.
  - If the component returns, the batch contains the position of the event and what the component has published, which its arguments permit. Otherwise it contains the failure alone. The specification does not know why a call fails: a panic, an event that is not permitted, a blob that is missing and a batch that is too large are failures of the component.
- `signed` holds only of what the holder of the key has signed (Ed25519).
- The types of the standard library that Aeneas does not define do what `Locket/Code/TypesExternal.lean` and `Locket/Code/FunsExternal.lean` state: a `BTreeMap` is a sorted list of entries, a `BTreeSet` one of elements, and strings have the order of their code points. These are definitions, not axioms.
- `Clone` of a value returns, and returns the same value.
- The translation by Charon and Aeneas preserves the meaning of the code, and `rustc` compiles it correctly.
- The axioms of Lean: `propext`, `Classical.choice`, `Quot.sound`. The check prints those of each main theorem, and fails if there is another or a `sorry`.

## Checking

```console
$ nix build .#checks.aarch64-linux.proofs -L
$ nix develop .#proofs --command proofs/check.sh
```

Both translate `crates/protocol` again and check every proof. The second one writes the translation to `Locket/Code/Types.lean` and `Locket/Code/Funs.lean`, and compiles only what has changed. In the translation, the modules `key` and `log` have the names `key_rs` and `log_rs`. `toolchain.nix` pins the releases of Charon, Aeneas, Lean and Mathlib, which use about 5.5 GB, for aarch64-linux. Aeneas requires the version of Lean and of Mathlib. Only `Locket/Code` imports them.
