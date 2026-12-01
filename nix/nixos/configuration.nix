# options.belmont on NixOS, added to configuration.nix's submodule: the NixOS release the host was
# first installed with, its system.stateVersion, which `state-version` states; the platforms it
# builds for under binfmt; and the hypervisor it runs on as a guest, whose shares it mounts, with
# guest.nix. Its
# users are normal users with homes. The options' types read no `pkgs`, which
# nixpkgs.hostPlatform derives from them.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.belmont;
  inherit (import ../shares.nix lib) shares;

  # A guest's shares, each at its path below its user's home, `users.users.<user>.home`.
  mounts = lib.optionals (cfg.hypervisor != null) (
    shares (user: config.users.users.${user}.home) cfg.hypervisor.users cfg.hypervisor.shares
  );
in
{
  options.belmont = mkOption {
    type = types.submodule {
      options = {
        state-version = mkOption {
          type = types.str;
          description = "The NixOS release the host was first installed with, as `state-version` states it.";
        };
        emulated-systems = mkOption {
          type = types.listOf types.str;
          description = "The platforms the host builds for under emulation.";
        };
        google-cloud = mkOption {
          type = types.bool;
          default = false;
          description = "Whether the host is a Compute Engine instance.";
        };
        ports = mkOption {
          type = types.listOf (
            types.submodule {
              options = {
                protocol = mkOption {
                  type = types.enum [
                    "tcp"
                    "udp"
                  ];
                  description = "The ports' protocol.";
                };
                from = mkOption {
                  type = types.port;
                  description = "The first port.";
                };
                to = mkOption {
                  type = types.port;
                  description = "The last port.";
                };
              };
            }
          );
          default = [ ];
          description = "The ports the host serves to the internet, each range of its protocol.";
        };
        hypervisor = mkOption {
          type = types.nullOr (
            types.submodule {
              options = {
                users = mkOption {
                  type = types.listOf types.str;
                  description = "The users the guest shares with its hypervisor, whose folders it mounts.";
                };
                shares = mkOption {
                  type = types.listOf types.str;
                  description = "The folders, each a path relative to home, the guest mounts below each of those users' homes.";
                };
              };
            }
          );
          default = null;
          description = "The darwin host the host runs on as its guest; null on a machine of its own.";
        };
      };
    };
    internal = true;
  };

  config = {
    # A guest mounts each share at its path. A share the hypervisor does not offer leaves its
    # path empty and the boot unaffected.
    fileSystems = lib.listToAttrs (
      map (
        share:
        lib.nameValuePair share.path {
          device = share.tag;
          fsType = "virtiofs";
          options = [ "nofail" ];
        }
      ) mounts
    );

    # The directories between a user's home and a share belong to the user, as the rest of the
    # home does: systemd creates a mount point's missing parents as root.
    systemd.tmpfiles.settings."10-belmont-shares" = lib.listToAttrs (
      lib.concatMap (
        share:
        map (
          directory:
          lib.nameValuePair directory {
            d = {
              inherit (share) user;
              inherit (config.users.users.${share.user}) group;
              mode = "0755";
            };
          }
        ) share.parents
      ) mounts
    );

    # The kernel takes the name from systemd-sysctl, which a switch restarts when its
    # configuration changes, so a host converged from the base system runs under its name.
    boot.kernel.sysctl."kernel.hostname" = lib.mkIf (cfg.name != null) cfg.name;
    system.stateVersion = cfg.state-version;
    users.users = lib.genAttrs cfg.users (_: {
      isNormalUser = lib.mkDefault true;
    });
    boot.binfmt.emulatedSystems = cfg.emulated-systems;

    # The firewall admits each range of ports the host serves.
    networking.firewall.allowedTCPPortRanges = map (port: { inherit (port) from to; }) (
      lib.filter (port: port.protocol == "tcp") cfg.ports
    );
    networking.firewall.allowedUDPPortRanges = map (port: { inherit (port) from to; }) (
      lib.filter (port: port.protocol == "udp") cfg.ports
    );

    # A Compute Engine instance's serial port is a console, which Compute's serial port output
    # reads: on Arm a PL011, `ttyAMA0`; on x86 `ttyS0`, a console of every host already.
    boot.kernelParams =
      lib.mkIf (cfg.google-cloud && lib.hasPrefix "aarch64-" config.belmont.platform)
        [
          "console=ttyAMA0,115200"
        ];
  };
}
