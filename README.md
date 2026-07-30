# belmont

The 012 deploy plane: declared clusters of NixOS hosts, joined by a mesh, converging from a log.
`palm` reads `~/infra` (the cluster-data repo), authors the lock, and writes facts; every host runs
`belmont-nixos`, which derives its identity from a credential at each boot and converges from the
log. Nothing pushes: palm writes facts, hosts pull what they need.

## Layout

```
protocol/       the wire (package belmont.v1): log messages, credential, disk layout, the lock
mesh/           identity, endpoint, dispatch — portable; keys derive from host_root
image/          operator-side disk assembly: GPT, ESP (UKI + credential), optional closure pool
services/log/   the log service (belmont-log): iggy client, the Fold primitive, broker module
services/object/ the object service: blob store, nar cache, GC, replication
services/builder/ the builder service: the store edge (stage, pin, fetch, build) both invocations share
belmont-nixos/  the NixOS daemon: credential boot, mesh floor, converge, its unit module
palm/           parser, composer, driver + palm/cli (the palm binary)
runtime/        the data-plane host library + belmont-replay (apps from fixture tapes)
template/       the app scaffold palm new stamps
wit/            vendored wasi/spin packages + belmont:object, gated for drift and resolve
nix/            compose.nix (lock → nixosConfigurations) + route.nix + hardware/ + build/
flake.nix       wires everything; exposes lib.composeLock and lib.buildApp
```

## The pipeline

```
clusters/<c>/cluster.toml   (human-written)
        │
        ▼  palm apply       author → validate → lock → commit to main
clusters/<c>/cluster.lock   (generated, committed by palm — the only pin)
        │
        ▼  palm release     publish Build{revision, topology} over the mesh
        ▼  builder          build closures, sign, ingest, publish Deploy
        ▼  belmont-nixos    fold Deploy, realise, switch, publish Status
```

Every effect derives from exactly two inputs: the lock (which pins the tree) and the seed.
Evaluation and validation take the lock alone — `palm check` is seedless.

## Cluster services

`[cluster.services]` is what the cluster is; `[cluster.app-services]` is what apps consume. Every
service takes one shape — `{ hosts = [...] }` — with its knobs beside it.

```toml
[cluster.services]
log     = { hosts = ["dev-3"] }
builder = { hosts = ["local-server"], jobs = 2, cores = 4 }
object  = { hosts = ["local-server"], grace-days = 30 }

[cluster.app-services]
database = { hosts = ["dev-3"] }
```

`log` is the broker. `builder` turns released revisions into signed closures. `object` names the
store's durable holders; `grace-days` is the window an unrooted blob lingers — stated, never
defaulted. `database` is single-node postgres, loopback-bound, dialed over the mesh. The `relay`
key is reserved and refuses loudly — the mesh rides n0's default relays until the owned-relay
design lands.

## How a machine exists

One carrier: `palm build <cluster>/<host> --with-closure` assembles a raw disk — the host's UKI,
whose cmdline names that host's own toplevel; the host's credential beside it in the ESP; and the
closure the UKI names, in the pool. `--with-closure` is required: a disk without the pool names a
closure nothing on it holds, and its initrd has no way to fetch one. Written to a device or
uploaded as a cloud image, the machine boots UEFI, systemd hands the daemon its credential, and the
daemon derives its keys and converges. First boot is not special. Secrets travel inside the
closure, age-sealed to the hosts that place them, opened into tmpfs at activation.

## Commands

```sh
palm check   --cluster ~/infra/clusters/dev            # seedless: declaration, tree, lock agree
palm build   clusters/dev/dev-3 --with-closure --out … # a stamped disk, locally (closure required)
palm apply   --cluster … --seed … [--images <dir>]     # lock + cloud; never builds
palm release --cluster … --seed …                      # publish the Build fact
palm status  --cluster … --seed …                      # readiness, folded from the log
palm secret  --path … --seed …                         # seal (--reseal after placement changes)
```

## Gate

```
nix flake check
nix build .#checks.aarch64-linux.{nextest,clippy,lock-composes,route-merge,credential-envelope,template-replay,wit-resolve,wit-template-drift}
```

clippy `-D warnings`, nextest, lock-composes, credential-envelope, template-replay, treefmt,
wit-resolve, wit-template-drift — the host system's column, plus aarch64-linux built explicitly
through the declared linux-builder. The x86_64-linux column runs where a native x86_64-linux
builder exists (local-server, or CI later): nextest *executes* the workspace's binaries, which
emulation cannot make native. Run once per landing, before any push.
