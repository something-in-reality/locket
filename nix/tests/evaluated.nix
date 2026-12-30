# A flake that returns the evaluated `outputs` of another one, as an emulated machine takes minutes for the evaluation. What
# they refer to is built.
{ pkgs, outputs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
  # Everything is built, so another derivation takes the place of each.
  describe = lib.mapAttrs (_: it: it // { derivation = nothing.drvPath; });
  nothing = derivation {
    name = "nothing";
    system = platform;
    builder = "/bin/sh";
    args = [
      "-c"
      ": > $out"
    ];
  };
  flake = pkgs.writeText "flake.nix" "{ outputs = _: builtins.fromJSON (builtins.readFile ./outputs.json); }";
in
pkgs.runCommand "evaluated"
  {
    json = builtins.toJSON {
      inherit (outputs) locket secrets;
      # A store that has a derivation has its output, too.
      inherit nothing;
      legacyPackages.${platform} = lib.mapAttrs (_: describe) outputs.legacyPackages.${platform};
      packages = lib.optionalAttrs (outputs ? packages) {
        ${platform}.default = lib.getExe' outputs.packages.${platform}.default "locket";
      };
    };
    passAsFile = [ "json" ];
  }
  ''
    mkdir $out
    cp ${flake} $out/flake.nix
    cp $jsonPath $out/outputs.json
  ''
