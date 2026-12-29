# Proofs

Statements about Locket in [Lean](https://lean-lang.org), checked by its kernel.

## Layers

The design is a refinement in three layers: whatever a layer does, the one above it permits. The steps between the layers are not proved yet, so the statements below concern each layer by itself.

| Layer | Files | Contents |
|---|---|---|
| Specification | `Locket/Spec.lean` | the logs that are valid |
| Protocol | not written yet | processes, storage, crashes, takeover, compaction, hosts |
| Code | `Locket/Code/` | the functions of `crates/protocol`, translated by [Charon](https://github.com/AeneasVerif/charon) and [Aeneas](https://github.com/AeneasVerif/aeneas) |

`Locket/Host.lean` specifies a host, which does not trust the log. `Locket/Examples.lean` contains short histories, each with the verdict of the specification. Read these first.

## What is proved

Of every valid log (`Locket/Consequences.lean`):

- `numbered`: the configurations have the numbers 1, 2, 3 and so on.
- `handled_increases`: an app handles each event of a type at most once, in the order of the log.
- `answered_once`: a request has at most one answer.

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

- That the implementation of the log, the apps and the hosts refines the specification. Tests check this.
- That `Copy` and `Reboot` are not repeated without an effect: `next` requests them whatever was tried.
- That a `Machine` describes the host correctly, and that the caller of `next` performs the step that it returns.
- That a host acts as `Host.act` does.
- Anything about `log.rs`, the storage, BLAKE3 or NixOS.
- Progress: an event that is never handled does not make a log invalid.

The specification has no time, author, blob, secret, shape of a type or successor of a commit, and does not contain the response to a web request. A web request that publishes nothing is a transaction without events.

## Assumptions

- A component is a function of its input and the current values that it reads (wasmtime).
- `signed` holds only of what the holder of the key has signed (Ed25519).
- The translation by Charon and Aeneas preserves the meaning of the code, and `rustc` compiles it correctly.
- The axioms of Lean: `propext`, `Classical.choice`, `Quot.sound`. The check prints those of each main theorem, and fails if there is another or a `sorry`.

## Checking

```console
$ nix build .#checks.aarch64-linux.proofs -L
$ nix develop .#proofs --command proofs/check.sh
```

Both translate `crates/protocol` again and check every proof. The second one writes the translation to `Locket/Code/Translated.lean` and compiles only what has changed. `toolchain.nix` pins the releases of Charon, Aeneas, Lean and Mathlib, which use about 5.5 GB, for aarch64-linux. Aeneas requires the version of Lean and of Mathlib. Only `Locket/Code` imports them.
