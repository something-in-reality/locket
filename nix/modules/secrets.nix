# The sealed files a host reads, which `secrets`, the component on the host that places them,
# writes below /run/secrets, root's: a unit's at /run/secrets/<name>, a user's at
# /run/secrets/<user>/<name>. How a unit reads one, and how a user's directory is made, is its
# class's (nixos.nix, darwin.nix).
#
# locket.secrets.services.<unit>.<name> = true: the sealed file
# `modules/<module>/<part>/secrets/<name>.secret` of a part the host is, which the service <unit>
# reads. The name is no user's.
#
# locket.secrets.users.<name> = true: the sealed file each of the host's users reads: the user's
# own `users/<user>/secrets/<name>.secret`, or else a part's of that name, at
# /run/secrets/<user>/<name>. The host's users are its people: on NixOS each normal user, on a
# Mac each user whose home is below /Users.
#
# locket.requirements.secrets: what the host reads, as `deploy` reads it: the names its units
# read, each once, and the names each user reads, by user.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.locket.secrets;

  # The names the host's units read, each once.
  services = lib.sort lib.lessThan (
    lib.unique (lib.concatLists (lib.mapAttrsToList (_: lib.attrNames) cfg.services))
  );

  # The host's people: on NixOS each normal user, on a Mac each user whose home is below /Users,
  # where macOS places a person's home.
  people = lib.attrNames (
    lib.filterAttrs (
      _: user: user.isNormalUser or (lib.hasPrefix "/Users/" (toString user.home))
    ) config.users.users
  );
in
{
  options.locket.secrets = {
    users = mkOption {
      type = types.attrsOf (types.enum [ true ]);
      default = { };
      example = {
        git-token = true;
      };
      description = "The sealed files each of the host's users reads, by name, each `true`: the user's own `users/<user>/secrets/<name>.secret`, or else a part's, at `/run/secrets/<user>/<name>`.";
    };

    services = mkOption {
      type = types.attrsOf (types.attrsOf (types.enum [ true ]));
      default = { };
      example = {
        stalwart.resend-key = true;
      };
      description = "The sealed files each service reads, by its unit and then the file's name, each `true`: `modules/<module>/<part>/secrets/<name>.secret` of a part the host is. On NixOS the unit is a systemd service, which reads the file as its credential of that name; on a Mac a launchd daemon, which reads it at /run/secrets/<name>.";
    };
  };

  options.locket.requirements.secrets = mkOption {
    type = types.attrsOf types.anything;
    readOnly = true;
    internal = true;
    default = {
      inherit services;
      users = lib.genAttrs people (_: lib.attrNames cfg.users);
    };
    description = "The sealed files the host reads, as `deploy` reads them: the names its units read, and each of its people's names, by user.";
  };

  config.assertions = map (name: {
    assertion = !lib.elem name people;
    message = "secret `${name}` of `locket.secrets.services` is named as the user `${name}`, whose secrets are at `/run/secrets/${name}`";
  }) services;
}
