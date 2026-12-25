A provider of accounts for [Locket](https://github.com/something-in-reality/locket).

```console
$ nix develop        # The toolchain, and the crates and the WIT of the locket that `flake.lock` names.
$ cargo test
$ nix flake check    # The component and its tests, as a locket builds them.
```
