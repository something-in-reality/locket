# The log service's build: the foreign broker binary and the credential
# renderer its module (default.nix) launches, contributed to every host's pkgs
# — and the broker again as `IGGY_SERVER`, the log node the crate's
# cross-machine tests spawn on loopback.
{ ... }:
{
  perSystem =
    { config, pkgs, ... }:
    {
      packages = {
        # The log node, from the Apache Iggy monorepo at the server tag that
        # pairs with the `iggy` client the log crate uses. Its own lockfile,
        # outside the workspace; hwloc is needed at build and runtime.
        # Built on darwin too: it is what the log crate's tests run against,
        # and the CI checks run them on every system.
        iggy-server = config.workspace.craneLib.buildPackage {
          pname = "iggy-server";
          version = "0.8.0";
          src = pkgs.fetchFromGitHub {
            owner = "apache";
            repo = "iggy";
            tag = "server-0.8.0";
            hash = "sha256-WeqS6XVnDiTJlSs+AdOmBrQIZh5reW9YWbzm0sk34o0=";
          };
          cargoExtraArgs = "--package server --bin iggy-server";
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.hwloc ];
          doCheck = false;
          strictDeps = true;
        };

        # The broker's root credential, rendered on the log host from its
        # own credential — the unit that runs before the broker.
        belmont-log-credential = config.workspace.bin "belmont-log-credential" "-p belmont-log --bin belmont-log-credential";
      };

      workspace = {
        hostPackages = { inherit (config.packages) iggy-server belmont-log-credential; };
        env.IGGY_SERVER = "${config.packages.iggy-server}/bin/iggy-server";
      };
    };
}
