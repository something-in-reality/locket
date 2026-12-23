# The user `user`, who reads the sealed file `token`: on NixOS they keep `notes`; on a Mac they are
# the primary user. Their home holds `.gitconfig`.
{
  nixos = {
    locket.secrets.token.owner = "user";
    environment.persistence."/persist".users.user.directories = [ "notes" ];
  };
  darwin = {
    locket.secrets.token.owner = "user";
    system.primaryUser = "user";
  };
}
