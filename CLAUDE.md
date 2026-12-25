# Working on Locket

These are the rules for whoever changes this repository. Read these three first, whole:

- [`README.md`](README.md): what Locket is, and for whom.
- [`DESIGN.md`](DESIGN.md): how it works, beginning with the path of one deploy.
- [`SPECIFICATION.md`](SPECIFICATION.md): what it guarantees, one sentence for each rule.

A fact stands in one of them alone. A commit that makes a sentence of theirs wrong corrects it.

## Method

- **One way to do each thing.** Where two mechanisms do one job, delete one. Where a case needs a branch of its own,
  the model is wrong. Derive state instead of storing it.
- When the design does not cover a case, stop and say so. Do not add a branch for it.
- Settle a module's public items before its bodies. When a module is replaced, delete it, and have it written by
  somebody who has not read the old one.

## Code

- Use the ecosystem's crate as its maintainers mean it to be used, and its types directly.
- A decision is a pure function of what was observed, with typed refusals. What acts on it is thin.
- A library returns its `thiserror` enum, whose causes are `#[source]`. Whether an error may pass later is decided
  once, where it is detected. Only the command uses `anyhow`.
- No `unsafe` but in generated bindings and the launcher. No `unwrap` outside tests; `expect` names the invariant.
- A crate's interface is what its `lib.rs` exports. An item that is public for a test alone is a defect. What the
  simulation gives a kernel (clock, seed, network) is not.
- `kernel` knows no component's logic, no provider, no TLS, and what no topic means. Components do not name each
  other.
- A type is in `schema` only if it is signed, stored or sent, or if two crates must agree on it.
- Interface types are generated from the WIT, never written by hand.
- Changing a byte of `bin/launcher` costs each Mac's owner a grant of Full Disk Access.

## Text

What a person reads is in the register of cargo, rustc and the standard library. Use the ordinary word. A message is
lowercase, without a period, and says what went wrong and with what: `failed to read credential at {path}`. What to do
about it is a `help:` line. A comment says what the code does, never its history: one sentence on a public item, and
on anything else only what its name and its type do not say.

Documentation is written as that of Rust's standard library: a first sentence that says what the thing is, short
sentences, usual words, and an example early.

## Tests

Standard Rust testing.

1. *Unit tests*, beside the code. A pure function has property tests: carrying out a plan gives what was wanted, and
   planning again gives nothing. The format of what is stored or signed is pinned.
2. *Integration tests*, `tests/whole`. They run whole lockets in a deterministic simulation, with failures drawn from
   a seed, and use only what a person can use: the files, the command, the log and an app's hostname. Every rule of
   `SPECIFICATION.md` belongs there, and `tests/whole/main.rs` lists what is not checked yet. A failure prints the
   seed that repeats it (`LOCKET_SEEDS`; `LOCKET_SHRINK=1` shortens it, `LOCKET_TELL=1` prints each step).

A new rule is a sentence in `SPECIFICATION.md` and a check in `tests/whole`. Before writing a test for a fault, look
for the design in which it cannot happen. A test that breaks while the code is right is a bad test, and goes. Assert
values, and text only where a person reads it.

There is one fixture, `Declaration::default()`, `Files::default()` and `nix/checks/fixture`, and a test states only
what it needs otherwise. A name says the role and is never a person's: `user` and `other-user`, a host by what it
does.

## Checking

`nix/cg` is cargo, one run at a time on a machine. A branch runs the tests of what it changed. The commit that is
released runs everything once: `nix/gate --full`, and three more: `LOCKET_MAC=<host> nix/gate mac`, the flake's checks
on a Mac; `nix build .#switching`, which boots the real image, switches it, and breaks a switch and a boot; and
`nix build .#restore`, in which a machine that lost its disk restores itself.

## Release

A release is a commit `chore: release <version>` that changes the file `version`. It copies
`core/kernel/declarations/current.*` to the name of its version, which every later release has to read. The crates
have no number of their own, so a release compiles no dependency again.
