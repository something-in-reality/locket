NOTE: STALE!

# belmont

The 012 deploy layer: declared clusters of NixOS hosts, joined by a mesh, converging from a log.
`palm` reads `~/infra` (the cluster-data repo), authors the lock, and writes facts; every host runs
`belmont-nixos`, which mints its identity from a credential at each boot and converges from the
log. Nothing pushes: palm writes facts, hosts pull what they need.

## Layout

```
identity/       the seed hierarchy: root mints clusters, clusters mint hosts; one key per citizen
protocol/       the wire (package belmont.v1): log messages, credential, disk layout, the lock
mesh/           endpoint, dispatch — portable transport; it carries the keys it is handed
image/          operator-side disk assembly: GPT, ESP (UKI + credential), optional closure pool
services/log/   the log service (belmont-log): iggy client, the Fold primitive, broker module
services/object/ the object service: blob store, nar cache, GC, replication
services/builder/ the builder service: the store edge (stage, pin, fetch, build) both invocations share
belmont-nixos/  the NixOS daemon: credential boot, mesh runtime, converge, its unit module
palm/           parser, composer, driver + palm/cli (the palm binary) + palm/nix (compose.nix, route.nix)
flake.nix       wires everything; exposes lib.composeLock
```

## The pipeline

```
clusters/<c>/cluster.toml   (human-written)
        │
        ▼  palm apply       author → validate → lock → commit to main
clusters/<c>/cluster.lock   (generated, committed by palm — the only pin)
        │
        ▼  a BUILD fact     Build{revision, topology} on the log
        ▼  builder          build closures, ingest, publish Deploy
        ▼  belmont-nixos    fold Deploy, realise, switch, publish Status
```

Every effect derives from exactly two inputs: the lock (which pins the tree) and the seed.
Evaluation and validation take the lock alone — `palm check` is seedless.

## Cluster services

`[cluster.services]` is what the cluster is; `[cluster.app-services]` is what apps consume. Every
service takes one form — `{ hosts = [...] }` — with its knobs beside it.

```toml
[cluster.services]
log     = { hosts = ["dev-3"] }
builder = { hosts = ["local-server"], jobs = 2, cores = 4 }
object  = { hosts = ["local-server"], grace-days = 30 }

[cluster.app-services]
database = { hosts = ["dev-3"] }
```

`log` is the broker. `builder` turns released revisions into closures. `object` names the
store's durable replicas; `grace-days` is how long an unrooted blob is kept — stated, never
defaulted. `database` is single-node postgres, loopback-bound, dialed over the mesh. The `relay`
key is reserved and refuses loudly — the mesh uses n0's default relays until the owned-relay
design lands.

## How a machine exists

One image format: `palm build <cluster>/<host> --with-closure` assembles a raw disk — the host's UKI,
whose cmdline names that host's own toplevel; the host's credential beside it in the ESP; and the
closure the UKI names, in the pool. `--with-closure` is required: a disk without the pool names a
closure nothing on it holds, and its initrd has no way to fetch one. Written to a device or
uploaded as a cloud image, the machine boots UEFI, systemd passes the daemon its credential, and the
daemon mints its keys and converges. First boot is not special. Secrets travel inside the
closure, age-sealed to the endpoint ids of the hosts that place them, opened into tmpfs at
activation.

## Commands

```sh
palm check   --cluster ~/infra/clusters/dev            # seedless: declaration, tree, lock agree
palm build   clusters/dev/dev-3 --with-closure --out … # a content-addressed disk (closure required)
palm apply   --cluster … --seed … [--images <dir>]     # lock + cloud; never builds
palm status  --cluster … --seed …                      # readiness, folded from the log
palm secret  --path … --seed …                         # seal (--reseal after placement changes)
```

## CI checks

```
nix flake check
nix build .#checks.aarch64-linux.{nextest,clippy,lock-composes,route-merge,credential}
```

clippy `-D warnings`, nextest, lock-composes, route-merge, credential, treefmt — the
host system's column, plus aarch64-linux built explicitly
through the declared linux-builder. The x86_64-linux column runs where a native x86_64-linux
builder exists (local-server, or CI later): nextest *executes* the workspace's binaries, which
emulation cannot make native. Run once per landing, before any push.
