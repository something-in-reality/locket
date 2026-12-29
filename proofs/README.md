# Proofs

Statements about Locket in [Lean](https://lean-lang.org), checked by its kernel.

## Layers

The design is a refinement in three layers: whatever a layer does, the one above it permits. It is proved between the protocol and the specification, and not yet between the code and the protocol.

| Layer | Files | Contents |
|---|---|---|
| Specification | `Locket/Spec.lean` | the logs that are valid |
| Protocol | `Locket/Protocol.lean` | processes that open the log, the storage, batches, lost messages, crashes, takeover |
| Code | `Locket/Code/` | the functions of `crates/protocol`, translated by [Charon](https://github.com/AeneasVerif/charon) and [Aeneas](https://github.com/AeneasVerif/aeneas) |

`Locket/Host.lean` specifies a host, which does not trust the log. `Locket/Examples.lean` contains short histories, each with the verdict of the specification. Read these first. `Locket/Run.lean` contains a run of the protocol.

## What is proved

Of every valid log (`Locket/Consequences.lean`):

- `numbered`: the configurations have the numbers 1, 2, 3 and so on.
- `handled_increases`: an app handles each event of a type at most once, in the order of the log.
- `answered_once`: a request has at most one answer.

Of every run of the protocol, with any number of processes (`Locket/Refinement.lean`):

- `refines`: the log of the storage is valid at any time, and a step leaves it as it is or adds entries at its end. So the statements above hold of it.
- `durable`: an acknowledged batch with events stays in the log at the position that was acknowledged. For one without events, the transaction publishes nothing after the log up to that position. Each page that a host has received contains the events of the log up to its position.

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
- Compaction and expiry, which the protocol does not contain yet.
- That `Copy` and `Reboot` are not repeated without an effect: `next` requests them whatever was tried.
- That a `Machine` describes the host correctly, and that the caller of `next` performs the step that it returns.
- That a host acts as `Host.act` does.
- Anything about the storage, BLAKE3 or NixOS.
- Progress: an event that is never handled does not make a log invalid, and a run of the protocol can stop at any step.

The protocol has no time and no limits on sizes. The specification has no time, author, blob, secret, shape of a type or successor of a commit, and does not contain the response to a web request. A web request that publishes nothing is a transaction without events.

## Assumptions

- A component is a function of its input and the current values that it reads (wasmtime).
- The storage creates a file only if its name does not exist, keeps it, and lists every file that it has created.
- Two batches have different ids, which are random numbers of 128 bits.
- A batch names every value that its transaction has read (`Batch.Computed`).
- A caller ignores a reply with an earlier position than one that it has received. The implementation does not do this yet; `stale_read` in `Locket/Run.lean` shows a log that becomes invalid without it.
- `signed` holds only of what the holder of the key has signed (Ed25519).
- The translation by Charon and Aeneas preserves the meaning of the code, and `rustc` compiles it correctly.
- The axioms of Lean: `propext`, `Classical.choice`, `Quot.sound`. The check prints those of each main theorem, and fails if there is another or a `sorry`.

## Checking

```console
$ nix build .#checks.aarch64-linux.proofs -L
$ nix develop .#proofs --command proofs/check.sh
```

Both translate `crates/protocol` again and check every proof. The second one writes the translation to `Locket/Code/Translated.lean` and compiles only what has changed. `toolchain.nix` pins the releases of Charon, Aeneas, Lean and Mathlib, which use about 5.5 GB, for aarch64-linux. Aeneas requires the version of Lean and of Mathlib. Only `Locket/Code` imports them.
