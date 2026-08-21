# belmont

The 012 deploy layer: declared clusters of NixOS hosts, joined by a mesh, converging from a log. The
log carries all interprocess communication. Every host runs `belmont-nixos`, which mints its identity
from a credential at each boot and converges from the log. Nothing pushes; hosts pull what they need.

## Layout

```
identity/          the seed hierarchy: a root mints clusters, a cluster mints hosts
lock/              cluster.lock: the grammar, the tree walk, build and verify, the spec render
secrets/           the symmetric envelope over the seed hierarchy: seal, open, rewrap
protocol/          the wire (package belmont.v1): log messages, credential, disk layout, machine
mesh/              the portable mesh: bind, dial, route
proc/              the subprocess edge: nix, as build realises with it and lock fetches with it
build/             what a declaration produces: NixOS closures and the disk a machine boots from
services/log/      the log service (belmont-log): the broker client and the fold every reader is
services/object/   the object service: the blob store, the nar cache, GC, replication
services/builder/  the builder service: watch main, build what is due, ingest, publish
belmont-nixos/     the NixOS host daemon: credential boot, mesh runtime, converge, its unit module
flake.nix          the aggregator: every crate's nix/ contributes its own module
```

## The pipeline

```
clusters/<c>/cluster.toml   the declaration, authored
clusters/<c>/cluster.lock   its resolutions, authored with the seed and committed
        │
        ▼  Head      the builder's observation that remote main moved
        ▼  Build     one attempted build of one host's generation
        ▼  Deploy    a host's whole desired state at one revision
        ▼  Status    what that host reports it is running
```

Every effect derives from exactly two inputs: the lock, which pins the tree, and the seed. Evaluation
and verification take the lock alone.

## Gates

```
cargo build
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
cargo test --workspace --doc
cargo doc
cargo fmt --all --check
nix flake check
```

`nix flake check` runs the `nextest`, `clippy` and `treefmt` checks per system. Run once per landing,
before any push.

## Operating

The operator-facing verbs are being rebuilt as the `cli` crate and are documented with it.
