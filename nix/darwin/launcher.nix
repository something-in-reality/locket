# The launcher launchd runs as a Mac's daemon `belmont`.
{ inputs, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      system,
      ...
    }:
    {
      packages = lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
        # The launcher launchd runs as a Mac's daemon `belmont`, built by `launcher-nixpkgs` alone,
        # so neither its store path nor its bytes change with the cluster's nixpkgs or with
        # belmont.
        launcher =
          inputs.launcher-nixpkgs.legacyPackages.${system}.runCommandCC "belmont-launcher"
            { meta.mainProgram = "belmont-launcher"; }
            ''
              mkdir -p $out/bin
              $CC -O2 -Wall -Werror -o $out/bin/belmont-launcher ${./launcher.c}
            '';
      };
    };
}
