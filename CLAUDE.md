# palm — agent orientation

palm is the tool of the 012 host plane: it reads a cluster-data repo and
produces machines. The design ledger lives in the data repo —
`~/infra/docs/plan.md` — read it first. This repo is also the template that
future 012 applications scaffold from.

## Shape

- `crates/palm-core` — the pure core: `model` (Manifest → World contract),
  `worldgen` (the one reader), `identity` (seed → host roots → protocol keys). Builds
  twice: an rlib the CLI links, and a wasm component exporting the
  `palm:host` control world (the artifact hostd runs).
- `crates/mesh` — the transport seam: iroh endpoint construction, the static
  roster, the control protocol (ALPN `012/control/0`, one JSON request per
  bi-stream, FIN-framed). palm dials through it; hostd accepts through it.
- `crates/hostd` — the host daemon, the licensed native layer: load the
  identity key, run the endpoint, make components callable, wire
  capabilities. It routes control requests into palm.wasm (fresh
  instantiation per request) and implements the guest's `mesh` import
  against the live endpoint. Native code moves bytes to and from
  components; it never interprets them.
- `crates/palm` — the CLI shell (`new`, `deploy`, `status`); every effect
  goes through `effects.rs`/`scaffold.rs`/`status.rs`. Scaffold templates
  live in `crates/palm/templates/` and ship inside the binary.
- `nix/world.nix` — the one interpreter: world.json → nixosConfigurations.
  It interprets exactly what worldgen enumerated; it discovers nothing.
- `nix/app.nix` — the 012 application shape, a flake-parts module exported
  as `flakeModules.app`: toolchain (palm's rust-toolchain.toml, exact pin),
  crane + .wit-aware filter, component package, devshell, checks, treefmt.
  One artifact, distributed by import, never by copy. Per-app variation is
  module options (`app012.{name,crate,devPackages,testEnv,keepSources}`).
- `wit/` — the `palm:host` contract.
- `flake.nix` — imports its own `flakeModules.app` (palm is the first app
  of its template) and adds the CLI, hostd, and nixosConfigurations. The
  `data` input is the cluster-data repo; the CLI wires the real location on
  every invocation (users pass `--data`).

## Verification

`nix flake check` here answers one question: is the tool correct (crate
builds, component build, treefmt). Declaration validity is the CLI's job,
run against a data repo. `nix fmt` = nixfmt + rustfmt + taplo.

## Rules

- Errors are handled; no `expect`/`unwrap` in tool code.
- Comments describe what is (Ousterhout); no future-tense markers.
- Toolchain: Rust pinned in rust-toolchain.toml (exact version; bumps are
  explicit diffs), `wasm32-wasip2` (re-evaluate p3 at tier 2 + stable
  wasmtime), wasmtime 45, plain `cargo build` + wit-bindgen, iroh 1.0.0-rc.1
  with static roster dialing — mDNS finds LAN peers opportunistically; no
  wide-area lookup service exists.
