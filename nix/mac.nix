# What a Mac has before its first deployment.
{ self, pkgs }:
let
  platform = pkgs.stdenv.hostPlatform.system;
  launcherPkgs = self.inputs.launcher-nixpkgs.legacyPackages.${platform};
in
{
  # The program that starts what needs Full Disk Access, and remains its parent. macOS knows it by its path and its hash,
  # so neither its source, with the comments, nor this derivation changes.
  launcher =
    launcherPkgs.runCommandCC "locket-launcher"
      {
        nativeBuildInputs = [ launcherPkgs.rustc ];
        meta.mainProgram = "Locket";
      }
      ''
        mkdir -p $out/bin
        rustc --edition 2024 -C opt-level=2 -C strip=symbols -o $out/bin/Locket \
          ${./launcher/main.rs}
      '';

  # The system that `install.sh` activates. Its daemon joins the locket and switches to the system of the host.
  first-system =
    (self.inputs.nix-darwin.lib.darwinSystem {
      modules = [
        (import ./darwin.nix {
          packages = self.packages.${platform};
          public = false;
        })
        (
          { config, ... }:
          {
            nixpkgs.hostPlatform = platform;
            system.stateVersion = config.system.maxStateVersion;
          }
        )
      ];
    }).system;
}
