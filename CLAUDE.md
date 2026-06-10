# palm — agent orientation

palm is the tool of the 012 host plane: it reads a cluster-data repo and
produces machines. The design ledger lives in the data repo —
`~/infra/docs/plan.md` — read it first. This repo is also the template that
future 012 applications scaffold from.

## Shape

- `crates/palm-core` — the pure core: `model` (Manifest → World contract),
  `worldgen` (the one reader), `identity` (seed → roots → faces). Builds
  twice: an rlib the CLI links, and a wasm component exporting the
  `palm:host` control world (the artifact hostd runs).
- `crates/palm` — the CLI shell (`new`, `deploy`, `status`); every effect
  goes through `effects.rs`/`scaffold.rs`. Scaffold templates live in
  `crates/palm/templates/` and ship inside the binary.
- `nix/world.nix` — the one interpreter: world.json → nixosConfigurations.
  It interprets exactly what worldgen enumerated; it discovers nothing.
- `wit/` — the `palm:host` contract.
- `flake.nix` — the template shape (flake-parts + crane + rust-toolchain).
  The `data` input is the cluster-data repo; the CLI wires the real location
  on every invocation (users pass `--data`). nixosConfigurations are palm's
  outputs, generated from data.

## Verification

`nix flake check` here answers one question: is the tool correct (crate
builds, component build, treefmt). Declaration validity is the CLI's job,
run against a data repo. `nix fmt` = nixfmt + rustfmt + taplo.

## Rules

- Errors are handled; no `expect`/`unwrap` in tool code.
- Comments describe what is (Ousterhout); no future-tense markers.
- Toolchain: stable Rust, `wasm32-wasip2` (re-evaluate p3 at tier 2 + stable
  wasmtime), wasmtime 45, plain `cargo build` + wit-bindgen, iroh 1.0.0-rc.1
  with static roster dialing (no discovery service).
