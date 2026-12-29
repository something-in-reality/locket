# Proofs

Statements about Locket in [Lean](https://lean-lang.org), checked by its kernel.

## Layers

The design is a refinement in three layers: whatever a layer does, the one above it permits. It is proved between the protocol and the specification, and not yet between the code and the protocol.

| Layer | Files | Contents |
|---|---|---|
| Specification | `Locket/Spec.lean` | the histories that are valid |
| Protocol | `Locket/Protocol.lean` | processes that open the log, the storage, batches, lost messages, crashes, takeover, compaction, expiry |
| Code | `Locket/Code/` | the functions of `crates/protocol`, translated by [Charon](https://github.com/AeneasVerif/charon) and [Aeneas](https://github.com/AeneasVerif/aeneas) |

`Locket/Host.lean` specifies a host, which does not trust the log. `Locket/Examples.lean` contains short histories, each with the verdict of the specification. Read these first. `Locket/Run.lean` contains a run of the protocol with a takeover and a compaction, and shows for several of its rules a history that is invalid without them.

## What is proved

Of every valid history (`Locket/Consequences.lean`):

- `numbered`: the configurations have the numbers 1, 2, 3 and so on.
- `handled_increases`: an app handles each event of a type at most once, in the order of the log.
- `answered_once`: a request has at most one answer.

Of every run of the protocol, with any number of processes (`Locket/Refinement.lean`):

- `refines`: the history of all durable batches is valid at any time, and a step leaves it as it is or adds entries at its end. So the statements above hold of it. The history also contains the events that have expired.
- `readable`: the files in the storage are enough at any time, also during a compaction. A process that opens the log finds the current event of every key, and no value of a key that has been removed.
- `durable`: an acknowledged batch with events stays in the history at the position that was acknowledged. For one without events, the transaction publishes nothing after the history up to that position. A page of the current state that a host has received has the current event of every key at its position. A page of the events after a position lacks only events that are not current.

An app that has not handled an event within 30 days after another one has replaced it does not receive it. The transaction `call` names these events, and the specification permits this only for events that are not current.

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

- That `log.rs` and the rest of the implementation refine the protocol. Tests check this.
- That an event is kept for 30 days: the protocol has no time, so an event that is not current can expire at once.
- That a blob is kept while an event references it. The protocol has no blobs.
- That `Copy` and `Reboot` are not repeated without an effect: `next` requests them whatever was tried.
- That a `Machine` describes the host correctly, and that the caller of `next` performs the step that it returns.
- That a host acts as `Host.act` does.
- Anything about the storage, BLAKE3 or NixOS.
- Progress: an event that is never handled does not make a history invalid, and a run of the protocol can stop at any step.

The protocol has no limits on sizes. The specification has no time, author, blob, secret, shape of a type or successor of a commit, and does not contain the response to a web request. A web request that publishes nothing is a transaction without events.

## Assumptions

- A component is a function of its input and the current values that it reads (wasmtime).
- The storage creates a file of a write only if its name does not exist, keeps each file until it is deleted, and lists every file that it has. A process that opens the log reads the files as they are at one moment.
- Two batches have different ids, which are random numbers of 128 bits.
- A batch names every value that its transaction has read (`Batch.Computed`).
- A caller uses the current state, and the reply to a batch without events, only if its position is not before one that the caller has received.
- What a compaction deletes was not superseded only by an event after the end of the compaction. Such an event is younger than 30 days.
- `signed` holds only of what the holder of the key has signed (Ed25519).
- The translation by Charon and Aeneas preserves the meaning of the code, and `rustc` compiles it correctly.
- The axioms of Lean: `propext`, `Classical.choice`, `Quot.sound`. The check prints those of each main theorem, and fails if there is another or a `sorry`.

## Checking

```console
$ nix build .#checks.aarch64-linux.proofs -L
$ nix develop .#proofs --command proofs/check.sh
```

Both translate `crates/protocol` again and check every proof. The second one writes the translation to `Locket/Code/Translated.lean` and compiles only what has changed. `toolchain.nix` pins the releases of Charon, Aeneas, Lean and Mathlib, which use about 5.5 GB, for aarch64-linux. Aeneas requires the version of Lean and of Mathlib. Only `Locket/Code` imports them.
