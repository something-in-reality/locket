# The dev shell and the formatter. In the shell a `locket` built by cargo reads its components
# from target/components, laid out as the package `components`.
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
        env = workspace.wasmEnv;
        shellHook = ''
          export LOCKET_COMPONENTS="$PWD/target/components"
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
