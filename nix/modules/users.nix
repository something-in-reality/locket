# The module of a host that has users, `locket.users`, which lib.outputs gives such a host: on NixOS
# each user is a normal user with its home below /home; on a Mac an account with its home below
# /Users. Each user's managed files are hjem's: a file of the user's home that lib.outputs places,
# and on NixOS each sealed file `locket.secrets.users` names with a path, linked from that path
# below the user's home to the user's copy (secrets.nix). A managed file replaces a file already at
# its path.
{ self, class }:
{ config, lib, ... }:
{
  imports = [ self.inputs.hjem."${class}Modules".default ];

  users.users = lib.genAttrs config.locket.users (
    user:
    {
      nixos.isNormalUser = lib.mkDefault true;
      darwin.home = lib.mkDefault "/Users/${user}";
    }
    .${class}
  );

  hjem.clobberByDefault = true;
  hjem.users = lib.genAttrs config.locket.users (
    user:
    lib.optionalAttrs (class == "nixos") {
      files = lib.mapAttrs' (
        name: secret: lib.nameValuePair secret.path { source = "/run/secrets/${user}/${name}"; }
      ) (lib.filterAttrs (_: secret: secret.path != null) config.locket.secrets.users);
    }
  );
}
