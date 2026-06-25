# The native host plane: the daemon every buildable host runs (palmd), the
# operator's tool (palm), and the cluster relay binary. All build from the
# workspace through palm's shared crane toolchain (nix/toolchain.nix).
{ ... }:
{
  perSystem =
    { config, pkgs, ... }:
    let
      inherit (config.palmBuild) craneLib args;

      # The relay is the iroh-relay binary with its `server` feature — a build
      # cargo cannot request from the workspace (features can't be set on a
      # transitive dep), so it is fetched and built as its own crate. The
      # version comes from the lock that already pins iroh-relay (a dep of the
      # iroh client), so relay and client cannot drift. The hash is the one
      # irreducible literal: fetchCrate hashes the unpacked source, distinct
      # from the lock's .crate-tarball checksum, so it cannot be derived from it.
      irohRelayVersion =
        let
          lock = builtins.fromTOML (builtins.readFile ../Cargo.lock);
        in
        (builtins.head (builtins.filter (p: p.name == "iroh-relay") lock.package)).version;
      irohRelaySrc = pkgs.fetchCrate {
        pname = "iroh-relay";
        version = irohRelayVersion;
        hash = "sha256-FA7u8H/IJXZENJiMEUQvY2J4+gcjFlV54KSL8uMieOw=";
      };
    in
    {
      packages = {
        # The host daemon: the native layer (wasmtime + iroh) every buildable
        # host runs.
        palmd = craneLib.buildPackage (
          args
          // {
            pname = "palmd";
            cargoExtraArgs = "-p palmd";
            doCheck = false;
          }
        );

        # palm: the operator's tool — deploy a cluster, scaffold an app.
        palm = craneLib.buildPackage (
          args
          // {
            pname = "palm";
            cargoExtraArgs = "-p palm";
            doCheck = false;
          }
        );

        # The cluster relay: the iroh-relay binary at the version the lock pins
        # for the iroh client (see irohRelaySrc), built with its server feature.
        iroh-relay = craneLib.buildPackage {
          pname = "iroh-relay";
          version = irohRelayVersion;
          src = irohRelaySrc;
          cargoExtraArgs = "--features server";
          doCheck = false;
          strictDeps = true;
        };
      };
    };
}
