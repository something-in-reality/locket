# The native host plane: the daemon every buildable host runs (network), the
# deploy tool (palm), and the cluster relay binary. All build from the
# workspace through palm's shared crane toolchain (nix/build/toolchain.nix).
{ ... }:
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

      # iroh-relay needs --features server, which cargo can't set on a transitive dep.
      # The version comes from Cargo.lock (iroh already pins it), so relay and client
      # can't drift. The hash is irreducible: fetchCrate hashes unpacked source, which
      # differs from the lock's tarball checksum.
      irohRelayVersion =
        let
          lock = builtins.fromTOML (builtins.readFile ../../Cargo.lock);
        in
        (builtins.head (builtins.filter (p: p.name == "iroh-relay") lock.package)).version;
      irohRelaySrc = pkgs.fetchCrate {
        pname = "iroh-relay";
        version = irohRelayVersion;
        hash = "sha256-lQtHjNcqz54WiCYW1z0FqMjiogyPqpKyieHyIKDAsas=";
      };
    in
    {
      packages =
        # The workspace binaries, one map: package name -> the cargo scope
        # that builds it (mirroring the cross block below).
        lib.mapAttrs
          (
            pname: cargoExtraArgs:
            craneLib.buildPackage (
              args
              // {
                inherit pname cargoExtraArgs;
                doCheck = false;
              }
            )
          )
          {
            network = "-p network";
            # palm binary; the crate is palm-cli.
            palm = "-p palm-cli";
            palm-daemon = "-p palm-daemon";
            # The fixture-replay harness (012-replay): the runtime host in its
            # tape seat, run by every app's replay check (nix/build/app.nix).
            replay = "-p runtime --bin 012-replay";
          }
        // {
          iroh-relay = craneLib.buildPackage {
            pname = "iroh-relay";
            version = irohRelayVersion;
            src = irohRelaySrc;
            cargoExtraArgs = "--features server";
            doCheck = false;
            strictDeps = true;
          };

          # The log node, from the Apache Iggy monorepo at the server tag that
          # pairs with the `iggy` client the log crate speaks. Its own lockfile,
          # outside the workspace; hwloc is needed at build and runtime.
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
        }
        # Foreign palm-daemon for enrollment images: rustc dies under qemu
        # emulation, so a host builds the installer's daemon by cross-compiling
        # natively.
        // lib.mapAttrs' (
          target: cross:
          lib.nameValuePair "palm-daemon-cross-${target}" (
            cross.craneLib.buildPackage (
              cross.args
              // {
                pname = "palm-daemon";
                cargoExtraArgs = "-p palm-daemon";
                doCheck = false;
              }
            )
          )
        ) config.palmBuild.cross;
    };
}
