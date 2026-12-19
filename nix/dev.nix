# The dev shell, the gate and the formatter. The shell holds the toolchain and the commands of
# nix/, each run from the working tree it is called in: `locket-check`, the tree's one type check;
# `locket-gate`, the gate, which is also the app `nix run .#gate`; and `cg`, cargo in the dev
# shell, one run at a time. A `locket` built by cargo there reads its components from
# target/components, which the gate lays out. `nix fmt`, and `treefmt` in the shell, format the
# Rust with the toolchain's rustfmt in the workspace's edition, and the nix with nixfmt; the gate's
# step `fmt` runs it, so the flake has no check of its own for it.
{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    {
      config,
      pkgs,
      workspace,
      ...
    }:
    let
      # The command `name`, which runs the command `script` of the working tree's nix/.
      command =
        name: script:
        pkgs.writeShellApplication {
          inherit name;
          runtimeInputs = [
            pkgs.coreutils
            pkgs.direnv
            pkgs.fd
            pkgs.findutils
            pkgs.gawk
            pkgs.git
            pkgs.gnused
            pkgs.util-linux
          ];
          text = ''
            exec bash "$(git rev-parse --show-toplevel)/nix/${script}" "$@"
          '';
        };
    in
    {
      apps.gate = {
        program = command "locket-gate" "gate";
        meta.description = "The proof of a batch of commits: fmt, tree, wasm, clippy, test, fuzz and doc";
      };

      devShells.default = pkgs.mkShell {
        packages = [
          workspace.toolchain
          pkgs.cargo-nextest
          # The fuzz targets of fuzz/, which the gate runs over their corpora.
          pkgs.cargo-fuzz
          pkgs.wasm-tools
          config.treefmt.build.wrapper
          (command "locket-check" "check")
          (command "locket-gate" "gate")
          (command "cg" "cg")
        ];
        # tokio's unstable interfaces on this machine's target, in the shell alone: a test's runtime
        # draws its randomness from a seed (`runtime::Builder::rng_seed`). The package builds
        # tokio without them.
        env = workspace.wasmEnv // {
          "CARGO_TARGET_${pkgs.stdenv.hostPlatform.rust.cargoEnvVarTarget}_RUSTFLAGS" =
            "--cfg tokio_unstable";
        };
        shellHook = ''
          export LOCKET_COMPONENTS="$PWD/target/components"
        '';
      };

      treefmt = {
        projectRootFile = "flake.nix";
        flakeCheck = false;
        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          package = workspace.toolchain;
          inherit ((builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package) edition;
        };
      };
    };
}
