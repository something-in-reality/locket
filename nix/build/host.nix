# The native host plane: the daemon every buildable host runs (member), the
# deploy tool (palm), the replay harness, and the two foreign binaries a
# cluster's services are — the log node and the relay. All build through palm's
# shared crane toolchain (nix/build/toolchain.nix).
# The plane's own binaries are Linux; darwin is an operator seat, and carries
# palm and the replay harness alone.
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
        lib.mapAttrs workspaceBin {
          # palm binary; the crate is palm-cli.
          palm = "-p palm-cli";
          # The fixture-replay harness (012-replay): the runtime host in its
          # tape seat, run by every app's replay check (nix/build/app.nix).
          replay = "-p runtime --bin 012-replay";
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
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
          {
            member = workspaceBin "member" "-p member";

            iroh-relay = craneLib.buildPackage {
              pname = "iroh-relay";
              version = irohRelayVersion;
              src = irohRelaySrc;
              cargoExtraArgs = "--features server";
              doCheck = false;
              strictDeps = true;
            };
          }
          # Foreign member daemon for the disk image: rustc dies under qemu
          # emulation, so a host builds the image's daemon by cross-compiling
          # natively.
          // lib.mapAttrs' (
            target: cross:
            lib.nameValuePair "member-cross-${target}" (
              cross.craneLib.buildPackage (
                cross.args
                // {
                  pname = "member";
                  cargoExtraArgs = "-p member";
                  doCheck = false;
                }
              )
            )
          ) config.palmBuild.cross
        );
    };
}
