# options.locket on NixOS, added to configuration.nix's submodule: the NixOS release the host was
# first installed with, its system.stateVersion, which `state-version` states; the platforms it
# builds for under binfmt; the UDP port its endpoint binds, which its firewall admits; and the
# hypervisor it runs on as a guest, whose shares it mounts, with guest.nix. Beside them it declares
# `displays`, which modules set: a guest's displays, which its hypervisor's system reads into the
# guest's file. Its users are normal users with homes. The options' types read no `pkgs`, which
# nixpkgs.hostPlatform derives from them.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.locket;
  inherit (import ../shares.nix lib) shares;

  # A guest's shares, each at its path below its user's home, `users.users.<user>.home`.
  mounts = lib.optionals (cfg.hypervisor != null) (
    shares (user: config.users.users.${user}.home) cfg.hypervisor.users cfg.hypervisor.shares
  );
in
{
  options.locket = mkOption {
    type = types.submodule {
      options =
        lib.mapAttrs (_: import ../configured.nix) {
          state-version = mkOption {
            type = types.str;
            description = "The NixOS release the host was first installed with, as `state-version` states it.";
          };
          emulated-systems = mkOption {
            type = types.listOf types.str;
            description = "The platforms the host builds for under emulation.";
          };
          port = mkOption {
            type = types.port;
            description = "The UDP port the host's endpoint binds, protocol::Relay::PORT, which the firewall admits.";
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
            description = "The darwin host the host runs on as its guest; null on a machine of its own.";
          };
        }
        // {
          displays = mkOption {
            type = types.ints.u32;
            default = 0;
            description = "The guest's displays, each a window covering one of its hypervisor's screens; 0, headless. The hypervisor powers a guest with a display off at stop instead of saving it, so it boots at each start. A host that is not a guest has none.";
          };
        };
    };
  };

  config = {
    assertions = [
      {
        assertion = cfg.displays == 0 || cfg.hypervisor != null;
        message = "host `${toString cfg.name}` sets `locket.displays` to ${toString cfg.displays}, but it is no guest: only a guest has displays";
      }
    ];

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
    systemd.tmpfiles.settings."10-locket-shares" = lib.listToAttrs (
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

    # The firewall admits the endpoint's port, so a peer's first packet reaches it with no relay.
    networking.firewall.allowedUDPPorts = [ cfg.port ];

    # On Arm the PL011 serial port, `ttyAMA0`, is a console where the machine has one, as a Compute
    # Engine instance does, whose serial port output reads it; on x86 the serial port is `ttyS0`,
    # a console of every host already.
    boot.kernelParams = lib.mkIf (lib.hasPrefix "aarch64-" config.locket.platform) [
      "console=ttyAMA0,115200"
    ];
  };
}
