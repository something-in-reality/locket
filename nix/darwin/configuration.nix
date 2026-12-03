# options.locket on a darwin host, added to configuration.nix's submodule: the nix-darwin state
# version the host was first installed with, its system.stateVersion, which `state-version` states;
# the guests it runs, which guests.nix runs under launchd; and the commands that switch its system,
# which locket.nix lets its primary user, and so its process, run as root. Its users are accounts of the Mac
# with their homes below /Users.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ../shares.nix lib) home;
  cfg = config.locket;
in
{
  options.locket = mkOption {
    type = types.submodule {
      options = lib.mapAttrs (_: import ../configured.nix) {
        state-version = mkOption {
          type = types.ints.positive;
          description = "The nix-darwin state version the host was first installed with, as `state-version` states it.";
        };
        guests = mkOption {
          type = types.listOf (
            types.submodule {
              options = {
                name = mkOption {
                  type = types.str;
                  description = "The guest's host name.";
                };
                memory = mkOption {
                  type = types.ints.positive;
                  description = "The guest's memory in bytes.";
                };
                disk = mkOption {
                  type = types.ints.positive;
                  description = "The size of the guest's disk in bytes.";
                };
                image = mkOption {
                  type = types.str;
                  description = "The path of the disk the guest boots from, which `locket deploy` on the Mac writes.";
                };
                users = mkOption {
                  type = types.listOf types.str;
                  description = "The users both the guest and the host carry.";
                };
                shares = mkOption {
                  type = types.listOf types.str;
                  description = "The folders, each a path relative to home, of the host's primary user, which runs the guest, that the guest mounts below that user's home.";
                };
                nested-virtualization = mkOption {
                  type = types.bool;
                  default = false;
                  description = "Whether the guest runs with nested virtualization: it has `/dev/kvm`, and the hypervisor never saves its memory at stop, so it cold-boots at each start.";
                };
                sound = mkOption {
                  type = types.bool;
                  default = false;
                  description = "Whether the guest has the Mac's speakers and microphone; the hypervisor asks macOS for the microphone when it starts.";
                };
                displays = mkOption {
                  type = types.ints.u32;
                  description = "The guest's displays, each a window covering one of the Mac's screens, as the guest's own system states them in `locket.displays`; 0, headless. The hypervisor powers a guest with a display off at stop instead of saving it, so it boots at each start.";
                };
              };
            }
          );
          description = "The guests the host runs as their hypervisor.";
        };
        switch-commands = mkOption {
          type = types.listOf types.str;
          description = "The commands that switch the host's system as root, as sudoers states them, which its primary user runs without a password.";
        };
      };
    };
  };

  config = {
    system.stateVersion = cfg.state-version;
    users.users = lib.genAttrs cfg.users (user: {
      home = home user;
    });
  };
}
