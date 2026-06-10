# palm — agent orientation

palm is the tool of the 012 host plane: it reads a cluster-data repo and
produces machines. The design ledger lives in the data repo —
`~/infra/docs/plan.md` — read it first. This repo is also the template that
future 012 applications scaffold from.

## Shape

- `crates/model` — the contract: `Manifest` (what humans write) and `World`
  (what Nix consumes). One direction: manifest → world.
- `crates/palm` — the CLI (`new`, `deploy`, `status`; everything else is a library).
  Pure core (`worldgen`, `identity`); every effect goes through `effects.rs`.
  The pure core is the future wasm component.
- `nix/world.nix` — the one interpreter: world.json → nixosConfigurations.
  It interprets exactly what worldgen enumerated; it discovers nothing.
- `wit/` — the `palm:host` contract; `components/status` — the first guest.
- `flake.nix` — the `data` input is the cluster-data repo; the CLI overrides
  it on every invocation (`--override-input data`). nixosConfigurations are
  palm's outputs, generated from data.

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
