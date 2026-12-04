# The host's managed files as hjem's, under its owner, one of the host's users, at its path below
# the owner's home: each home file linked to `source`'s store copy of it, and for each user whose
# secrets the process opens, each secret of theirs locket.secrets names with a path, linked to
# `<user>/<name>` below the link services.locket.secrets. The link names its source as stated,
# so a secret's link follows each swap of the link. One user's path has one source, whether or
# not the user has the secret.
{ source }:
{ config, lib, ... }:
let
  inherit (config.locket) users files;
  opened = config.locket.process.secrets.users;
  owners = lib.subtractLists users (lib.unique (map (file: file.owner) files));
  linked = lib.filterAttrs (_: secret: secret.path != null) config.locket.secrets;
  claimed =
    map (file: {
      inherit (file) owner path;
      from = "`${file.source}`";
      source = source file.source;
    }) files
    ++ lib.concatLists (
      lib.mapAttrsToList (
        name: secret:
        map (owner: {
          inherit owner name;
          inherit (secret) path;
          from = "`locket.secrets.${name}.path`";
          source = "${config.services.locket.secrets}/${owner}/${name}";
        }) (lib.attrNames opened)
      ) linked
    );
  placed = lib.filter (file: !(file ? name) || opened.${file.owner} ? ${file.name}) claimed;
  claims = lib.groupBy (file: "~${file.owner}/${file.path}") claimed;
  duplicates = lib.filterAttrs (_: claimed: lib.length claimed > 1) claims;
in
{
  # A managed file replaces a file already at its path: the declaration states each home's
  # managed files.
  hjem.clobberByDefault = true;
  hjem.users = lib.genAttrs users (user: {
    files = lib.listToAttrs (
      map (
        file:
        lib.nameValuePair file.path {
          inherit (file) source;
          followSymlinks = false;
        }
      ) (lib.filter (file: file.owner == user) placed)
    );
  });
  assertions = [
    {
      assertion = owners == [ ];
      message = "files declared for users ${lib.concatStringsSep ", " owners} missing from the host's `users`";
    }
  ]
  ++ lib.mapAttrsToList (path: claimed: {
    assertion = false;
    message = "duplicate source for `${path}`: ${
      lib.concatMapStringsSep " and " (file: file.from) claimed
    }";
  }) duplicates;
}
