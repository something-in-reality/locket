# Belmont

A declarative, minimal-state build and app infrastructure.

## Layout

- `crates/` in dependency order: `identity`, `ssh`, `nix`, `log`, `object`, `protocol`,
  `provision`, `closure`, `declaration`, `build`, `daemon`. `bin/belmont` is the one program.
- `nix/`: `lib.compose`, the NixOS and darwin modules, the package (`workspace.nix`), the cluster
  test.
- `README.md` says what belmont is; `ARCHITECTURE.md` holds the model and the invariants. Keep
  both short; update a line there when a change makes it false.
- The declaration belmont runs lives in `~/code/infrastructure`, a separate repository.

## Working here

- Tools load through direnv. Check a change with `cargo fmt --check`, `cargo clippy -p <crate>
  --all-targets -- --deny warnings` and `cargo test -p <crate>`; the workspace's own log crate is
  `-p log@0.0.0`.
- macOS-only code compiles on the Mac, in the dev shell: `belmont ssh laptop -- sh -c 'cd <path> &&
  nix develop -c cargo check -p daemon -p belmont --all-targets'`.
- On dev, run one build at a time.
- Never run a locally built `belmont apply` in `~/code/infrastructure`; measure in a scratch
  `git clone` of it.
- Never read or print a seed, token, key or `*.secret` file.

## Conventions

- Comments state what the code does. Errors are lowercase, one line, the thing named in backticks.
- A persisted form that changes bumps `nix/schema.nix`.
- Conventional commits; a breaking change carries `!`.

## Release

1. `cargo fmt --check`, clippy and tests for the workspace, then `nix flake check`; for a change
   to how a host is created, switched or reached, `nix build .#belmont.tests.cluster` as well.
2. Bump `version` in `nix/workspace.nix`, commit `chore: release <version>`, push, tag
   `green-<sha>`.
3. In `~/code/infrastructure`: `belmont update belmont`, `belmont plan`, `belmont apply`, and
   commit `clusters/<name>.lock`.
