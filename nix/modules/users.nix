# locket.users: the host's users, which its modules state. On NixOS each is a normal user, with its
# home below /home; on a Mac each is an account with its home below /Users. Definitions from several
# modules merge.
{ class }:
{ config, lib, ... }:
{
  options.locket.users = lib.mkOption {
    type = lib.types.listOf lib.types.str;
    default = [ ];
    example = [ "alice" ];
    description = "The host's users, by name.";
  };

  config.users.users = lib.genAttrs config.locket.users (
    user:
    {
      nixos.isNormalUser = lib.mkDefault true;
      darwin.home = lib.mkDefault "/Users/${user}";
    }
    .${class}
  );
}
