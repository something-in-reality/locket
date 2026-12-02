# The dev shell and the formatter.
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
      inherit (workspace) craneLib openssh;
    in
    {
      # The toolchain, cargo-nextest, and the inputs of the check that runs the workspace's tests.
      devShells.default = craneLib.devShell {
        checks = {
          inherit (config.checks) nextest;
        };
        packages = [ pkgs.cargo-nextest ];
        env.BELMONT_OPENSSH = openssh;
        # One cargo build directory for every worktree.
        shellHook = ''
          export CARGO_BUILD_BUILD_DIR="$HOME/.cache/belmont/build"
        '';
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
