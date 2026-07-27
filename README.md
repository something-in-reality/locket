# belmont

The 012 deploy plane. `palm` reads `~/infra` (the cluster-data repo) and
converges machines toward their declarations. `member` is the member daemon
every host runs. The two share no code — the key and the lock are the only
contracts that cross a host boundary.

## Layout

```
palm/           library + palm/cli (the palm binary)
member/         the member daemon (the 012-member binary): the mesh floor, the converge/build/deliver roles, and birth
event-log/      the log client — a thin front over Iggy
runtime/        the data-plane host library (member seats it on the log) + 012-replay (apps from fixture tapes)
template/       the app scaffold palm new stamps (interface/ layout, fixtures, committed transcripts)
wit/            the interface home: vendored wasi/spin packages + belmont:object, gated for drift and resolve
nix/            compose.nix (lock → nixosConfigurations) + cluster/ + hardware/ + substrate/ + build/
flake.nix       wires everything; exposes lib.composeLock, buildApp, memberImage, the app template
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

`[cluster]` names one-per-cluster roles onto hosts, each a bare host name:
`log` (the broker), `builder` (turns pushed revs into signed closures: it
consumes the Build fact, builds every host — its own included — ingests the
closures into the store, and publishes a Deploy per host; each member,
the builder's included, converges itself from those facts; as a table,
`[cluster.builder]` adds `jobs` — nix max-jobs, default 2 — and `cores`,
default the whole machine). The app-services
plane nests under `[cluster.app-services]`: `database = "<host>"` (single-node
postgres, loopback-bound, dialed over the mesh) and `object = ["<host>", …]`
(the store's durable holders; as a table, `[cluster.app-services.object]` adds
`grace_days`, default 7). Every credential a service reads derives from the seed
and is delivered — nothing key-shaped is ever declared. The
relay is not a host: `relay = "default"` borrows n0's public set,
`[cluster.relay]` declares our own substrate below the mesh, composed by
`relayImage` and converged by machine replacement. Dropping `[cluster.relay]`
decommissions it — the next push applies an empty cloud config that prunes
its resources.

## Gate

```
nix flake check
```

fmt (rustfmt + nixfmt via treefmt), clippy `-D warnings`, nextest, VM
integration tests. Run once per landing, before any push.

## Commands

```sh
palm push --cluster ~/infra/clusters/dev --seed ~/seed.key
```

`--seed` is the 32-byte hex root of trust. `palm push` is the plane's one
trigger: it re-authors every cluster's lock and cloud config, commits what
it wrote (palm's one auto-commit), and pushes — lock freshness is by
construction — then publishes the Build fact, delivers secrets to every born
host over the mesh, and converges cloud resources. The builder consumes the
Build and publishes a Deploy per host; each host's 012-member converges
itself. `palm image` takes the disk a machine is born from — one generic image
per architecture, or one host's, stamped with its medium.

## ssh

`palm ssh` is an ssh ProxyCommand — a seedless stdio bridge to a host's sshd
over the mesh, addressed from the committed lock. Paste once:

```
Host dev
  User dyl
  ProxyCommand palm ssh ~/infra/clusters/dev/%n
```
