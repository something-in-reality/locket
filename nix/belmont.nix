# services.belmont's options, the same in both classes: the host's one belmont process.
#
# Each is read-only. `secrets` and `sessions` are the paths the class's module shares with the
# process, which it passes on the command line; each class's module states `sessions`. `enable`
# and `process` are compose's alone: `process` is the table of the host's configuration that
# build renders for the process, which the class's module writes as TOML for its `--config`.
{ lib, pkgs, ... }:
{
  options.services.belmont = {
    enable = lib.mkOption {
      type = lib.types.bool;
      readOnly = true;
      description = "Whether the host runs belmont.";
    };
    secrets = lib.mkOption {
      type = lib.types.path;
      default = "/run/belmont-secrets";
      readOnly = true;
      description = "The link to the directory the process opens the host's secrets into.";
    };
    sessions = lib.mkOption {
      type = lib.types.path;
      readOnly = true;
      description = "The directory that holds each user's shpool socket.";
    };
    process = lib.mkOption {
      inherit (pkgs.formats.toml { }) type;
      readOnly = true;
      description = "What the host's process reads: its users, its secrets and its roles.";
    };
  };
}
