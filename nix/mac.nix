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
}
