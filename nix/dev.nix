# The dev shell and the formatter. In the shell a `locket` built by cargo reads its components
# from target/components, which nix/gate lays out as the package `components`, and the base
# images from target/images.
{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    { pkgs, workspace, ... }:
    {
      devShells.default = pkgs.mkShell {
        packages = [
          workspace.toolchain
          pkgs.cargo-nextest
          pkgs.wasm-tools
        ];
        # The OpenSSH the `ssh` crate names at compile time: one that reads nothing under /etc/ssh.
        env = workspace.wasmEnv // {
          LOCKET_OPENSSH = pkgs.opensshPackages.openssh;
        };
        shellHook = ''
          export LOCKET_COMPONENTS="$PWD/target/components" LOCKET_IMAGES="$PWD/target/images"
        '';
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          package = workspace.toolchain;
        };
      };
    };
}
