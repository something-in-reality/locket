# belmont

The 012 deploy plane. `palm` reads `~/infra` (the cluster-data repo) and
converges machines toward their declarations. `belmont-nixos` is the daemon
every host runs; it links `palm` for the lock, the medium, the deploy-plane
wire and the converge steps.

## Layout

```
palm/           library + palm/cli (the palm binary)
belmont-nixos/  the NixOS daemon (the belmont-nixos binary): the mesh floor, the converge/build/deliver roles, enrolment
services/log/   the log client (belmont-log) — a thin front over Iggy
runtime/        the data-plane host library (the daemon seats it on the log) + belmont-replay (apps from fixture tapes)
template/       the app scaffold palm new stamps (interface/ layout, fixtures, committed transcripts)
wit/            the interface home: vendored wasi/spin packages + belmont:object, gated for drift and resolve
nix/            compose.nix (lock → nixosConfigurations) + cluster/ + hardware/ + substrate/ + build/
flake.nix       wires everything; exposes lib.composeLock, buildApp, image, relayImage, the app template
```

Each crate carries a short README; `palm/README.md` is the module index.

## The pipeline

```
clusters/<c>/cluster.toml   (human-written)
        │
        ▼  palm push        resolve → lock → remote main
clusters/<c>/cluster.lock           (generated, committed by palm)
        │
        ▼  nix/compose.nix  interpret
nixosConfigurations         (closures)
```

## Cluster services

`[cluster.services]` is what the cluster is; `[cluster.app-services]` is what
apps consume. Every service takes one shape — `{ hosts = [...] }` — with its
knobs beside it.

```toml
[cluster.services]
log     = { hosts = ["dev-3"] }
builder = { hosts = ["local-server"], jobs = 2, cores = 4 }
object  = { hosts = ["local-server"], grace-days = 30 }

[cluster.app-services]
database = { hosts = ["dev-3"] }
```

`log` is the broker. `builder` turns pushed revs into signed closures: it
consumes the Build fact, builds every host — its own included — ingests the
closures into the store, and publishes a Deploy per host; each member, the
builder's included, converges itself from those facts. Its knobs are nix's:
`jobs` (`--max-jobs`, default 2), `cores` (`--cores`, default 0 — the whole
machine), and `memory`, the member unit's `MemoryMax` on builder hosts.
`object` names the store's durable holders, and `grace-days` the window a
tombstoned object lingers in — stated, never defaulted. `database` is single-node postgres,
loopback-bound, dialed over the mesh.

Every credential a service reads derives from the seed and is delivered —
nothing key-shaped is ever declared. The relay is not a host: `relay =
"default"` borrows n0's public set, `[cluster.relay]` declares our own
substrate below the mesh, composed by `relayImage` and converged by machine
replacement. Dropping `[cluster.relay]` decommissions it — the next push
applies an empty cloud config that prunes its resources.

## Gate

```
nix flake check --all-systems
```

clippy `-D warnings`, nextest, template-replay, treefmt (rustfmt + nixfmt),
wit-resolve, wit-template-drift. `--all-systems` is the gate: on darwin a bare
`nix flake check` exits 0 having omitted both Linux systems. Run once per
landing, before any push.

## Commands

```sh
palm push --cluster ~/infra/clusters/dev --seed ~/seed.key
```

`--seed` is the 32-byte hex root of trust. `palm push` is the plane's one
trigger: it re-authors every cluster's lock and cloud config, commits what
it wrote (palm's one auto-commit), and pushes — lock freshness is by
construction — then publishes the Build fact, delivers secrets to every
enrolled host over the mesh, and converges cloud resources. The builder
consumes the Build and publishes a Deploy per host; each host's belmont-nixos
converges itself. `palm image` takes the disk a machine boots — one generic
image per architecture, or one host's, stamped with its medium.

## ssh

`palm ssh` is an ssh ProxyCommand — a seedless stdio bridge to a host's sshd
over the mesh, addressed from the committed lock. Paste once:

```
Host dev
  User dyl
  ProxyCommand palm ssh ~/infra/clusters/dev/%n
```
