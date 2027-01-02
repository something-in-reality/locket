# A flake that returns the evaluated `outputs` of another one, as an emulated machine takes minutes for the evaluation. What
# they refer to is built.
{ pkgs, outputs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
  # Everything is built, so another derivation takes the place of each.
  built = lib.mapAttrs (_: it: it // { derivation = nothing.drvPath; });
  nothing = derivation {
    name = "nothing";
    system = platform;
    builder = "/bin/sh";
    args = [
      "-c"
      ": > $out"
    ];
  };
  flake = pkgs.writeText "flake.nix" ''
    {
      outputs =
        _:
        let
          outputs = builtins.fromJSON (builtins.readFile ./outputs.json);
          describe = builtins.mapAttrs (${builtins.readFile ../describe.nix});
          descriptions =
            it:
            describe { inherit (outputs) locket secrets; inherit (it) apps providers; } // { hosts = describe it.hosts; };
        in
        outputs
        // {
          legacyPackages = builtins.mapAttrs (_: it: it // { descriptions = descriptions it; }) outputs.legacyPackages;
          packages.${platform}.default = {
            type = "derivation";
            outPath = outputs.program.path;
            drvPath = outputs.program.derivation;
          };
        };
    }
  '';
in
pkgs.runCommand "evaluated"
  {
    json = builtins.toJSON {
      inherit (outputs) locket secrets;
      # A store that has a derivation has its output, too.
      inherit nothing;
      legacyPackages.${platform} = lib.mapAttrs (_: built) (
        removeAttrs outputs.legacyPackages.${platform} [ "descriptions" ]
      );
      # A set with `outPath` is a string in JSON.
      program = {
        path = outputs.packages.${platform}.default;
        derivation = nothing.drvPath;
      };
    };
    passAsFile = [ "json" ];
  }
  ''
    mkdir $out
    cp ${flake} $out/flake.nix
    cp $jsonPath $out/outputs.json
  ''
