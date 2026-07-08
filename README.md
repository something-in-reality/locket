# belmont

The 012 deploy plane. `palm` reads `~/infra` (the cluster-data repo) and
converges machines toward their declarations. `network` is the network daemon
every host runs. The two share no code — the key and the lock are the only
contracts that cross a host boundary.

## Layout

```
palm/           library + palm/cli (the palm binary) + palm/daemon (012-palm-daemon, the pull daemon and builder)
network/        the mesh floor (the 012-network binary)
event-log/      the log client — a thin front over Iggy
runtime/        the data-plane host: 012-runtime (apps from the log) + 012-replay (apps from fixture tapes)
template/       the app scaffold palm new stamps (interface/ layout, fixtures, committed transcripts)
wit/            the interface home: vendored wasi/spin packages + belmont:object, gated for drift and resolve
render/         the surface floor (the 012-render binary) + render/clock (prototype, redesign pending)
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
`log` (the broker), `cache` (the nix cache), `builder` (turns locks into
signed closures; palm publishes a build instruction and sheds building, but
the builder host itself is always converged directly by palm — the builder
cannot ride itself; as a table, `[cluster.builder]` adds `jobs` — nix
max-jobs, default 2 — and `cores`, default the whole machine). The app-services
plane nests under `[cluster.app-services]`: `database = "<host>"` (single-node
postgres, loopback-bound, carried over the mesh) and `object = ["<host>", …]`
(the store's durable holders; as a table, `[cluster.app-services.object]` adds
`grace_days`, default 7). Every credential a service reads derives from the seed
and is delivered — nothing key-shaped is ever declared. The builder pushes
its closures to the cache over attic's HTTP API — no client on the host. The
relay is not a host: `relay = "default"` borrows n0's public set,
`[cluster.relay]` declares our own substrate below the mesh, composed by
`relayImage` and converged by machine replacement. Dropping `[cluster.relay]`
decommissions it — the next deploy applies an empty cloud config that prunes
its resources.

## Gate

```
nix flake check
```

fmt (rustfmt + nixfmt via treefmt), clippy `-D warnings`, nextest, VM
integration tests. Run once per landing, before any push.

## Commands

```sh
palm push   --cluster ~/infra/clusters/dev --seed ~/seed.key
palm deploy --cluster ~/infra/clusters/dev --seed ~/seed.key
```

`--seed` is the 32-byte hex root of trust. `palm push` re-authors every
cluster's lock and cloud config, commits what it wrote (palm's one
auto-commit), and pushes — lock freshness is by construction. `palm deploy`
reads remote main, converges the local host, and publishes instructions the
other hosts' 012-palm-daemon agents consume — or one build instruction, when
the cluster names a builder.

## ssh

`palm ssh` is an ssh ProxyCommand — a seedless stdio bridge to a host's sshd
over the mesh, addressed from the committed lock. Paste once:

```
Host dev
  User dyl
  ProxyCommand palm ssh ~/infra/clusters/dev/%n
```
