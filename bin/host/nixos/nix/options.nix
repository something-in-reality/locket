# The host options: the typed surface modules write into and the composition
# reads. Defined beside the daemon that consumes it; build/nix/generic.nix
# imports it into every host.
{ lib, ... }:
{
  options.belmont = {
    persist = lib.mkOption {
      type =
        with lib.types;
        listOf (
          coercedTo str (d: { directory = d; }) (submodule {
            options = {
              directory = lib.mkOption {
                type = nullOr str;
                default = null;
                description = "A directory that survives whole.";
              };
              file = lib.mkOption {
                type = nullOr str;
                default = null;
                description = "A single file that survives: what the ssh host keys need, where persisting the parent directory would shadow generated siblings.";
              };
              user = lib.mkOption {
                type = str;
                default = "root";
              };
              group = lib.mkOption {
                type = str;
                default = "root";
              };
              mode = lib.mkOption {
                type = str;
                default = "0755";
              };
            };
          })
        );
      default = [ ];
      description = "What survives a reboot, declared by the module that owns each path, merged by composition, consumed by the pool.";
    };
    topology = lib.mkOption {
      type =
        with lib.types;
        nullOr (submodule {
          options = {
            log = lib.mkOption { type = listOf str; };
            object = lib.mkOption {
              type = listOf str;
              default = [ ];
            };
          };
        });
      default = null;
      description = "Where the cluster's services are: endpoint ids, minted from the cluster seed by whoever publishes the build and rendered into the closure, never learned at runtime. The one option composition writes and the daemon's module (bin/host/nixos/nix) reads into the daemon's config file.";
    };
    sealed = lib.mkOption {
      type = with lib.types; listOf (attrsOf anything);
      default = [ ];
      description = "The sealed placements this generation carries: lock::spec::File's own records, each with the store path of its ciphertext and where its plaintext lands. The records are untyped here because the lock states their shape once (protocol::Sealed reads them back); composition writes them and the daemon's module lays them in the toplevel, where the daemon opens them as it starts. A generic system carries none.";
    };
  };
}
