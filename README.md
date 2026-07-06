# belmont

The 012 deploy plane. `palm` reads `~/infra` (the cluster-data repo) and
converges machines toward their declarations. `irohd` is the network daemon
every host runs. The two share no code — the key and the lock are the only
contracts that cross a host boundary.

## Layout

```
palm/           library + palm/cli (the palm binary) + palm/daemon (palmd, the pull daemon)
irohd/          the network daemon
event-log/      the log client — a thin front over Iggy
nix/            the cluster interpreter (nix/interpreter) and build modules (nix/build)
flake.nix       wires everything; exposes lib.composeLock
```

## The pipeline

```
clusters/<c>/cluster.toml   (human-written)
        │
        ▼  palm lock        resolve → lock
clusters/<c>/cluster.lock           (generated, committed)
        │
        ▼  nix/interpreter/compose.nix  interpret
nixosConfigurations         (closures)
```

## Organs

`[cluster]` names one-per-cluster roles onto hosts: `log` (the broker),
`[cluster.cache]` (the nix cache — host + signing key), `builder` (turns
locks into signed closures; palm publishes a build instruction and sheds
building, but the builder host itself is always converged directly by palm —
the builder cannot ride itself). The relay is not a host: `[cluster.relay]`
declares substrate below the mesh, composed by `relayImage` and converged by
machine replacement.

## Gate

```
nix flake check
```

fmt (rustfmt + nixfmt via treefmt), clippy `-D warnings`, nextest, VM
integration tests. Run before every commit.

## Commands

```sh
palm lock   --cluster ~/infra/clusters/dev --seed ~/seed.key
palm deploy --cluster ~/infra/clusters/dev --seed ~/seed.key
```

`--seed` is the 32-byte hex root of trust. `palm lock` authors the lock;
`palm deploy` reads remote main (a stale committed lock refuses), converges
the local host, and publishes instructions the other hosts' palmd consumes —
or one build instruction, when the cluster names a builder.
