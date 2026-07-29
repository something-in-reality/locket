# The native host plane: the deploy tool (palm), the member daemon
# (belmont-nixos), the replay harness, and the foreign binary a cluster's log
# service is. All build through palm's shared crane toolchain
# (nix/build/toolchain.nix).
{ inputs, ... }:
{
  perSystem =
    {
      config,
      pkgs,
      lib,
      ...
    }:
    let
      inherit (config.palmBuild) craneLib args;

      # A workspace binary, named by its cargo scope; the checks own the tests.
      workspaceBin =
        pname: cargoExtraArgs:
        craneLib.buildPackage (
          args
          // {
            inherit pname cargoExtraArgs;
            doCheck = false;
          }
        );

    in
    {
      packages =
        lib.mapAttrs workspaceBin {
          # The fixture-replay harness (belmont-replay): the runtime host in its
          # tape seat, run by every app's replay check (nix/build/app.nix).
          replay = "-p runtime --bin belmont-replay";
          # The member daemon and the secrets opener beside it, composed into
          # every host (nix/compose.nix) under the names their own modules
          # launch them by. Both bins of the crate: the two are one boot
          # path — the same credential, the same derivation family.
          belmont-nixos = "-p belmont-nixos";
          # The broker's root credential, rendered on the log host from its
          # own credential — the unit that runs before the broker
          # (services/log/nix).
          belmont-log-credential = "-p belmont-log --bin belmont-log-credential";
        }
        // {
          # palm binary; the crate is palm-cli. The binary pins its own
          # belmont source, so the Rust that authors a lock and the Nix that
          # composes it are the same revision — `palm build` evaluates
          # composeLock from exactly this tree.
          palm = craneLib.buildPackage (
            args
            // {
              pname = "palm";
              cargoExtraArgs = "-p palm-cli";
              doCheck = false;
              BELMONT_FLAKE = "${inputs.self}";
            }
          );
        }
        // {
          # The log node, from the Apache Iggy monorepo at the server tag that
          # pairs with the `iggy` client the log crate speaks. Its own lockfile,
          # outside the workspace; hwloc is needed at build and runtime.
          # Built on darwin too: it is what the log crate's tests run against,
          # and the gate runs them on every system.
          iggy-server = craneLib.buildPackage {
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
        };
    };
}
