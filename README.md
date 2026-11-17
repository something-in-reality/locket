# belmont

belmont runs clusters of NixOS hosts from one declared directory. A builder turns each declaration
into systems, a log records what every host should run and does run, and each host moves itself to
the system the log names. Hosts reach each other over iroh, by name.

The design, the code map and the conventions are in [ARCHITECTURE.md](ARCHITECTURE.md).

## Use

```
belmont                    each host: declared, deployed, running
belmont lock               check, resolve, seal, publish
belmont build <host>       the image for a new machine
belmont exec [[<user>@]<host> [-- <command>]]
belmont read <topic> [--follow]
belmont secret <path>      seal a secret from standard input
belmont seed new           create the root seed
```

`belmont` reads the declaration in the current directory, or `BELMONT_INFRA`, and the root seed at
`$XDG_CONFIG_HOME/belmont/seed`, or `BELMONT_SEED`.

## A first cluster

1. `belmont seed new`.
2. Declare the cluster in `clusters/<name>/cluster.toml`. `tests/cluster/infra` is a complete
   small one: two hosts and one user.
3. `belmont lock` resolves and checks the declaration and writes `cluster.lock`. With no host
   running yet, it says nothing was published.
4. `belmont build <host>` writes `<host>.raw`. Write it to the machine's disk and boot it, the
   log's host first.
5. `belmont lock` again publishes. Each booted host converges, and `belmont` shows them agree.
6. From then on: edit the declaration, `belmont lock`.

## Develop

`nix develop` gives the toolchain. Per crate while iterating:

```
cargo check -p <crate>
cargo clippy -p <crate> --all-targets -- -D warnings
cargo nextest run -p <crate>
```

Once per landing:

```
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
cargo test --workspace --doc
cargo fmt --all --check
nix flake check
```

The end-to-end test boots the test cluster as two virtual machines from belmont's own images and
drives it through every verb. It needs Linux, KVM and the network, and takes about twenty minutes:

```
cargo test -p belmont --test cluster -- --ignored --nocapture
```
