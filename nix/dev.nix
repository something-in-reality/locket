# The dev shell and the formatter.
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
      inherit (pkgs.stdenv) hostPlatform;
      inherit (workspace) craneLib openssh;
    in
    {
      # The toolchain, cargo-nextest, and the inputs of the checks that run the workspace's tests
      # and its export walk.
      devShells.default = craneLib.devShell {
        checks = {
          inherit (config.checks) nextest;
        }
        // lib.optionalAttrs hostPlatform.isLinux { inherit (config.checks) exports; };
        packages = [ pkgs.cargo-nextest ];
        env.BELMONT_OPENSSH = openssh;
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
