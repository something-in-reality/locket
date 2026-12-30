# The disk with an empty root.
{ inputs, ... }:
{
  imports = [ inputs.locket.nixosModules.disk ];
  # On a new disk, this user takes the number that `counter` had.
  users.users.another = {
    isSystemUser = true;
    group = "another";
  };
  users.groups.another = { };
  systemd.targets.locket-restore.wants = [ "backdoor.service" ];
}
