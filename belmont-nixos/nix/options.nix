# The host options: the typed surface modules write into and palm's composer
# reads. Defined beside the daemon that consumes it; compose imports it into
# every host.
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
                description = "A single file that survives — what the ssh host keys need, where persisting the parent directory would shadow generated siblings.";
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
      description = "What survives a reboot — declared by the module that owns each path, merged by composition, consumed by the pool.";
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
      description = "Where the cluster's services are: endpoint ids, minted from the cluster seed by whoever publishes the build and rendered into the closure — never learned at runtime. The one option composition writes and the daemon's module (belmont-nixos/nix) reads into the daemon's config file.";
    };
    secrets = lib.mkOption {
      type =
        with lib.types;
        listOf (submodule {
          options = {
            source = lib.mkOption { type = path; };
            target = lib.mkOption { type = str; };
            owner = lib.mkOption { type = str; };
            group = lib.mkOption { type = str; };
          };
        });
      default = [ ];
      description = "Sealed files in the closure, and where activation opens each into tmpfs (under /run/belmont-secrets) — the declarations `belmont-secrets` acts on.";
    };
  };
}
