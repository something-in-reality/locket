# The user `alice`: on NixOS she keeps `notes`, its drafts as cache; on a Mac she is the primary
# user. Her home holds `.gitconfig`.
{
  nixos.locket.persistence.users.alice = {
    directories = [
      "notes"
      "notes/drafts"
    ];
    cache = [ "notes/drafts" ];
  };
  darwin.system.primaryUser = "alice";
}
