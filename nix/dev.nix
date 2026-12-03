# The dev shell, the local test run and the formatter.
{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    {
      config,
      lib,
      pkgs,
      workspace,
      ...
    }:
    let
      inherit (workspace) craneLib openssh;

      # The local test run, in the dev shell: the formatting, clippy with warnings denied, and the
      # workspace's tests in the dev profile, with the arguments given to `cargo nextest run`.
      gate = pkgs.writeShellApplication {
        name = "locket-gate";
        text = ''
          cargo fmt --check
          cargo clippy --workspace --all-targets --locked -- --deny warnings
          cargo nextest run --workspace --locked "$@"
        '';
      };
    in
    {
      # The toolchain, cargo-nextest, sccache as rustc's wrapper, its cache in `~/.cargo/build`
      # shared by every worktree, and the inputs of the check that runs the workspace's tests.
      # Incremental builds are off: sccache caches no incremental crate.
      devShells.default = craneLib.devShell {
        checks = {
          inherit (config.checks) tests;
        };
        packages = [
          pkgs.cargo-nextest
          pkgs.sccache
        ];
        env = workspace.componentEnv // {
          LOCKET_OPENSSH = openssh;
          RUSTC_WRAPPER = lib.getExe pkgs.sccache;
          CARGO_INCREMENTAL = "0";
          SCCACHE_CACHE_SIZE = "20G";
        };
        shellHook = ''
          export SCCACHE_DIR="$HOME/.cargo/build/sccache"
        '';
      };

      # `nix run .#test`: the local test run on the working tree of the flake the directory is in, in
      # that flake's dev shell, whose environment the build directory direnv's cargo warmed was
      # built in.
      apps.test = {
        type = "app";
        program = lib.getExe (
          pkgs.writeShellApplication {
            name = "locket-test";
            text = ''exec nix develop --command ${lib.getExe gate} "$@"'';
          }
        );
        meta.description = "Run the formatting check, clippy and the workspace's tests";
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          package = craneLib.rustfmt;
        };
        # The declaration crate's fixture: its bytes are hashed into the lock committed beside it.
        settings.global.excludes = [ "crates/declaration/tests/fixture/**" ];
      };
    };
}
