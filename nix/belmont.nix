# services.belmont's options, the same in both classes: the host's one belmont process.
#
# Importing the class's module runs the process. Each option is read-only. `secrets` is the path
# the class's module shares with the process, which it passes on the command line. `process` is
# compose's: the table of the host's configuration that build renders for the process, which the
# class's module writes as TOML for its `--config`.
{ lib, pkgs, ... }:
{
  options.services.belmont = {
    secrets = lib.mkOption {
      type = lib.types.path;
      default = "/run/belmont-secrets";
      readOnly = true;
      description = "The link to the directory the process opens the host's secrets into.";
    };
    process = lib.mkOption {
      inherit (pkgs.formats.toml { }) type;
      readOnly = true;
      description = "What the host's process reads: its users, its secrets and its roles.";
    };
  };
}
