# The user `alice`, who reads the sealed file `token`: on NixOS she keeps `notes`; on a Mac she is
# the primary user. Her home holds `.gitconfig`.
{
  nixos = {
    locket.secrets.token.owner = "alice";
    environment.persistence."/persist".users.alice.directories = [ "notes" ];
  };
  darwin = {
    locket.secrets.token.owner = "alice";
    system.primaryUser = "alice";
  };
}
