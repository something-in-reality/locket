# The launcher launchd runs as a Mac's daemon `locket`.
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
        # The launcher launchd runs as a Mac's daemon `locket`, built by `launcher-nixpkgs` alone,
        # so neither its store path nor its bytes change with the cluster's nixpkgs or with
        # locket.
        launcher =
          inputs.launcher-nixpkgs.legacyPackages.${system}.runCommandCC "locket-launcher"
            { meta.mainProgram = "locket-launcher"; }
            ''
              mkdir -p $out/bin
              $CC -O2 -Wall -Werror -o $out/bin/locket-launcher ${./launcher.c}
            '';
      };
    };
}
