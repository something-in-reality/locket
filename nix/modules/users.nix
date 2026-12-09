# The host's users, `locket.users`: on NixOS each a normal user with its home below /home; on a Mac
# each an account with its home below /Users. Each user's managed files are hjem's, a file of the
# user's home that lib.outputs places or a sealed file's link (secrets.nix); a managed file
# replaces a file already at its path.
{ class }:
{ config, lib, ... }:
{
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
