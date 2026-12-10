# The dev shell and the formatter. The shell holds the toolchain and the commands of the scripts
# under scripts/, each run from the working tree it is called in: `locket-check`, the tree's one
# type check; `locket-gate`, the whole build and every test; and `cg`, cargo in the dev shell, one
# run at a time. A `locket` built by cargo there reads its components from target/components,
# which the gate lays out, and realises a base image from the working tree's flake. `nix fmt` formats the Rust with
# the toolchain's rustfmt in the workspace's edition, and the nix with nixfmt.
{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    { pkgs, workspace, ... }:
    let
      # The command `name`, which runs the script `script` of the working tree's scripts/.
      command =
        name: script:
        pkgs.writeShellApplication {
          inherit name;
          runtimeInputs = with pkgs; [
            coreutils
            direnv
            fd
            findutils
            gawk
            git
            gnused
            util-linux
          ];
          text = ''
            exec bash "$(git rev-parse --show-toplevel)/nix/scripts/${script}" "$@"
          '';
        };
    in
    {
      devShells.default = pkgs.mkShell {
        packages = [
          workspace.toolchain
          pkgs.cargo-nextest
          pkgs.wasm-tools
          (command "locket-check" "check.sh")
          (command "locket-gate" "gate.sh")
          (command "cg" "cg.sh")
        ];
        env = workspace.wasmEnv // workspace.nativeEnv;
        shellHook = ''
          export LOCKET_COMPONENTS="$PWD/target/components" LOCKET_FLAKE="path:$PWD"
        '';
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          package = workspace.toolchain;
          inherit ((builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package) edition;
        };
      };
    };
}
