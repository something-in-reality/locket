# options.locket on NixOS, added to ../locket.nix's submodule: the NixOS release the host was first
# installed with, its system.stateVersion, which `state-version` states; the platforms it builds
# for under binfmt; the UDP port its endpoint binds, which its firewall admits; the locket's
# Google Cloud projects, each with its number, which a bucket's token audience names; and the
# hypervisor it runs on as a guest, whose shares guest.nix mounts. Beside them it declares
# devices.nix's devices, which modules set: a guest's, which its hypervisor's system reads into the
# guest's file, and of which a host that is no guest is refused any. Its users are normal users
# with homes. The options' types read no `pkgs`, which nixpkgs.hostPlatform derives from them.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.locket;
  devices = import ../devices.nix lib;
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
          google-cloud = mkOption {
            type = types.attrsOf (
              types.submodule {
                options.number = mkOption {
                  type = types.ints.positive;
                  description = "The project's number, which its account file states.";
                };
              }
            );
            description = "The locket's Google Cloud projects, each `accounts/google-cloud/<project>.toml`, by id.";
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
        // devices;
    };
  };

  config = {
    assertions = lib.mapAttrsToList (device: option: {
      assertion = cfg.${device} == option.default || cfg.hypervisor != null;
      message = "host `${toString cfg.name}` sets `locket.${device}` to ${builtins.toJSON cfg.${device}} and is no guest\nhelp: remove it, only a guest has ${device}";
    }) devices;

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
