# belmont

Declared clusters of NixOS hosts that converge from a log. The design, the code map and the
conventions are in [ARCHITECTURE.md](ARCHITECTURE.md).

## Gates

Per crate while iterating:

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
