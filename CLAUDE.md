# belmont

belmont is the 012 platform: declared clusters of NixOS hosts, joined by a mesh, running application
code as WebAssembly components. The platform owns deployment, transport and state, so apps stay
functional transforms.

## Components

`palm` is the operator tool. It reads `~/infra` — the cluster-data repo of cluster declarations,
features and sealed secrets — authors the lock, and converges cloud resources. Every host runs a
daemon that converges from the log. The log client fronts iggy, and the nix tree turns a lock
into a machine.

## Working towards

The restructure settled in `~/docs/transcripts/001/claude/056.md`: dissolve `nix/` across crate
boundaries, re-cut palm, narrow protocol to the wire, then the generic-image boot redesign, then
genesis. The app plane (runtime, template, wit) is deleted; it returns greenfield in a later phase.

```
protocol/          the wire
palm/              parser, composer, driver
image/             disk assembly
mesh/              identity, endpoint, dispatch
belmont-nixos/     the NixOS daemon
services/          log, object, builder
```

```
palm check      validate a declaration
palm build      a stamped image for one host
palm apply      author the lock, converge the cloud
palm release    publish a build
palm status     cluster readiness
```

## Conventions

Design authority is `~/docs/transcripts/`; the newest numbered document holds. New concepts and
interfaces are designed and reviewed deliberately; once a framework is agreed, implementation
details are Claude's.

Follow Ousterhout's principles when writing code. A comment states affirmatively what the code
beside it is for and how it is used, NEVER use negation; decisions, history and alternatives
live in the transcripts. Treat a stale comment as stale rather than as a constraint — a comment
describing a constraint tends to produce a workaround, when stepping back and redesigning would
dissolves the problem.

Names are roles — log, object, builder, database. Units, binaries and paths carry the `belmont-`
prefix; crates and WIT packages keep plain names. `012` is the company, not the system.

- Complexity is the cost that matters.
- State is minimised and derived.
- One way of doing a thing.
- Standard mechanisms over invented ones.
- Special-case handling signals a missing abstraction, usually an upstream one; delete rather than
  work around.
- The interface is the design: the CLI and the config grammar settle first.
- Parse rather than validate. Types carry the guarantee and invalid states stay unrepresentable.
- Design the long-term shape and build it once.
- Deep modules, narrow interfaces.
- Naming is design review.
- Pre-production — refresh the system in place of writing a migration.

Targeted `cargo nextest` while developing; `nix flake check` for the full suite.

- Conventional commits (`feat:`, `fix:`, `refactor:`, `docs:`, `test:`, `chore:`).
- One workspace version (semver). Pre-1.0: breaking bumps minor, else patch.
  A breaking change and its version bump land in the same commit.
