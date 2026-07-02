# The native host plane: the daemon every buildable host runs (irohd), the
# deploy tool (palm), and the cluster relay binary. All build from the
# workspace through palm's shared crane toolchain (nix/toolchain.nix).
{ ... }:
{
  perSystem =
    { config, pkgs, ... }:
    let
      inherit (config.palmBuild) craneLib args;

      # iroh-relay needs --features server, which cargo can't set on a transitive dep.
      # The version comes from Cargo.lock (iroh already pins it), so relay and client
      # can't drift. The hash is irreducible: fetchCrate hashes unpacked source, which
      # differs from the lock's tarball checksum.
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
        irohd = craneLib.buildPackage (
          args
          // {
            pname = "irohd";
            cargoExtraArgs = "-p irohd";
            doCheck = false;
          }
        );

        # palm binary; the crate is palm-cli.
        palm = craneLib.buildPackage (
          args
          // {
            pname = "palm";
            cargoExtraArgs = "-p palm-cli";
            doCheck = false;
          }
        );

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
