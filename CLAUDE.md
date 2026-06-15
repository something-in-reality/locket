# palm — agent orientation

palm is the tool of the 012 host plane: it reads a cluster-data repo and
produces machines. The design ledger lives in the data repo —
`~/infra/docs/plan.md` — read it first. This repo is also the template that
future 012 applications scaffold from.

## The binary map

Two binaries are native; everything else is a library or a component.

- **hostd** — the only native code on a member: load the identity key, run
  the mesh endpoint, make components callable, wire capabilities. Native
  code moves bytes to and from components; it never interprets them.
- **the reconciler** — the daemon that owns deploy and status. Pull-based:
  it pins data to a git remote and reconciles whenever the remote advances;
  the same program runs one pass by hand (break-glass). Deploy stays native
  (it drives nix, ssh, nixos-anywhere) until mesh-native deploy retires it.

Every operator action is **may-be-imperative** (creating a component repo,
minting a machine into the manifest, entering a secret) or **must-be-
declarative** (anything that changes what runs where — deploys, placement,
addresses). Interfaces give the second class no imperative door.

## Crates

- `crates/world` — the cluster as data: `model` (Manifest → World), `worldgen`
  (the one reader: walk, validate, enumerate), `cloud` (declarations →
  OpenTofu JSON). Pure; effects live with the shell that hosts it.
- `crates/identity` — seed → per-host roots → per-protocol keys (HKDF): the
  iroh/age/nix material palm delivers at deploy. Pure.
- `crates/mesh` — the transport seam: iroh endpoint construction, the static
  roster, the control protocol (ALPN `012/control/0`, one JSON request per
  bi-stream, FIN-framed). `Request` is `Status` | `Fleet`. The reconciler
  dials through it; hostd accepts through it.
- `crates/control` — the `palm:host` control component (wasm only):
  `status.get` reports this host; `status.fleet` folds the whole matrix by
  calling the `mesh.status-of` import for each peer. The artifact hostd runs.
- `crates/runtime` — the wasmtime embedding hostd is a thin shell over:
  `ControlHost`/`AppHost` instantiate a component per request, implement the
  guest's `mesh` import against the live endpoint (`status-of` dials a peer
  for the guest), and route bytes through `handle`.
- `crates/deploy` — the reconciler's core: the per-host state machine
  (fresh/member/unreachable) and the impure edge (nix, ssh, nixos-anywhere,
  tofu, secret sealing, identity minting). `reconcile()` is one pass.
- `crates/hostd` — the host daemon binary: a `main` wiring `runtime` + `mesh`,
  nothing else.
- `crates/reconciler` — the binary: `watch` (pull a data git remote, reconcile
  on advance), `reconcile` (one pass against a local tree — break-glass),
  `status` (ask one member to fold the fleet, then print it).

## Nix and contracts

- `nix/world.nix` — the one interpreter: world.json → nixosConfigurations. It
  interprets exactly what worldgen enumerated; it discovers nothing.
- `nix/app.nix` — the 012 application shape, a flake-parts module exported as
  `flakeModules.app`: toolchain (rust-toolchain.toml, exact pin), crane +
  .wit-aware filter, component package, devshell, checks, treefmt. One
  artifact, distributed by import. Per-app variation is module options
  (`app012.{name,crate,devPackages,testEnv,keepSources}`).
- `templates/app/` — the scaffold, as a flake template (`nix flake init -t
  <palm>#app`). The app's name lives in one place (`app012.name`); the crate
  and WIT package stay generic (`app`), so no substitution is needed and no
  scaffold binary exists.
- `wit/` — the `palm:host` contract: `types` (the report shape), `mesh`
  (peers / probe / status-of), `status` (get / fleet); the `control` world.
- `flake.nix` — imports its own `flakeModules.app` (palm is the first app of
  its template) and adds hostd, the reconciler, the relay, the DO seed image,
  nixosConfigurations, and `templates.app`. The `data` input is the
  cluster-data repo; the reconciler wires the real location each invocation.

## Verification

`nix flake check` here answers one question: is the tool correct (crate
builds, component build, clippy, treefmt). Declaration validity is the
reconciler's job, run against a data repo. `nix fmt` = nixfmt + rustfmt +
taplo.

## Rules

- Errors are handled; no `expect`/`unwrap` in tool code.
- Comments describe what is (Ousterhout); no future-tense markers.
- Toolchain: Rust pinned in rust-toolchain.toml (exact version; bumps are
  explicit diffs), `wasm32-wasip2` (re-evaluate p3 at tier 2 + stable
  wasmtime), wasmtime 45, plain `cargo build` + wit-bindgen, iroh 1.0.0-rc.1
  with static roster dialing — mDNS finds LAN peers opportunistically; no
  wide-area lookup service exists.
