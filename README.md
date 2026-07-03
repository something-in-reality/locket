# belmont

The 012 deploy plane. `palm` reads `~/infra` (the cluster-data repo) and
converges machines toward their declarations. `irohd` is the network daemon
every host runs. The two share no code — the key and the lock are the only
contracts that cross a host boundary.

## Layout

```
palm/           library + palm/cli (the palm binary)
irohd/          the network daemon
nix/            the cluster interpreter (compose.nix) and build modules
flake.nix       wires everything; exposes lib.composeLock
```

## The pipeline

```
clusters/<c>/cluster.toml   (human-written)
        │
        ▼  palm lock        resolve → lock
clusters/<c>/cluster.lock           (generated, committed)
        │
        ▼  nix/compose.nix  interpret
nixosConfigurations         (closures)
```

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

`--seed` is the 32-byte hex root of trust. `palm deploy` authors the lock,
converges the local host, and reports remote hosts as pending.
