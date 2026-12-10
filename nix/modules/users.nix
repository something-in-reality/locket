# The module of a host that has users, `locket.users`, which lib.outputs gives such a host: on NixOS
# each user is a normal user with its home below /home; on a Mac an account with its home below
# /Users. Each user's managed files are hjem's: a file of the user's home that lib.outputs places.
# A managed file replaces a file already at its path. hjem places no file of /run/secrets, so its
# activation reads nothing `secrets` writes.
#
# On NixOS, hjem's manifest of the files it placed, /var/lib/hjem, is kept across boots as the
# host's own state, as the paths of persistence.nix's `own` are: cache, which a created host makes
# anew. Kept, it lets hjem remove a file a later system no longer places.
{ self, class }:
{ config, lib, ... }:
{
  imports = [ self.inputs.hjem."${class}Modules".default ];

  config = {
    users.users = lib.genAttrs config.locket.users (
      user:
      {
        nixos.isNormalUser = lib.mkDefault true;
        darwin.home = lib.mkDefault "/Users/${user}";
      }
      .${class}
    );

    hjem.clobberByDefault = true;
  }
  // lib.optionalAttrs (class == "nixos") {
    locket.persistence = {
      directories = [ "/var/lib/hjem" ];
      cache = [ "/var/lib/hjem" ];
    };
  };
}
