# palm's build: the operator binary, wrapped over the tools its verbs shell
# out to — nix for every evaluation and build, git for the data repo's
# ceremonies, opentofu for the cloud plane — so the deploy tool carries its
# own hands wherever it is installed. The crate's tests shell `nix` too
# (`nix hash path` under check, `nix eval` under the compose tests), so palm
# declares the binary for the shared test runs.
{ inputs, ... }:
{
  perSystem =
    {
      config,
      pkgs,
      lib,
      ...
    }:
    {
      # palm binary; the crate is palm-cli. The binary pins its own
      # belmont source, so the Rust that authors a lock and the Nix that
      # composes it are the same revision — `palm build` evaluates
      # composeLock from exactly this tree.
      packages.palm = config.workspace.craneLib.buildPackage (
        config.workspace.args
        // {
          pname = "palm";
          cargoExtraArgs = "-p palm-cli";
          doCheck = false;
          BELMONT_FLAKE = "${inputs.self}";
          nativeBuildInputs = [ pkgs.makeBinaryWrapper ];
          postInstall = ''
            wrapProgram $out/bin/palm --prefix PATH : ${
              lib.makeBinPath [
                pkgs.nix
                pkgs.git
                pkgs.opentofu
              ]
            }
          '';
        }
      );

      workspace.tools = [ pkgs.nix ];
    };
}
