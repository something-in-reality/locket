# What each system of `workstation` has: the shell of the test's driver, and three services with state, which write to the
# journal whether they have found it.
{ lib, ... }:
let
  begin = ''
    if [ -e first ]; then echo "state: found"; else echo "state: none"; echo 1 > first; fi
  '';
in
{
  imports = [ ../../machine.nix ];
  nix.settings.substituters = lib.mkForce [ "http://192.168.1.1:5000" ];
  # The test starts each backup.
  systemd.timers.restic-backups-state.enable = false;

  services.locket.state = [ "/srv/photos" ];

  # Writes each number to one file and then to another. restic reads a large file between them.
  users.users.counter = {
    isSystemUser = true;
    group = "counter";
  };
  users.groups.counter = { };
  systemd.services.counter = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      User = "counter";
      StateDirectory = "counter";
    };
    script = ''
      cd /var/lib/counter
      ${begin}
      [ -e b ] || head -c 50000000 /dev/urandom > b
      number=$(cat a || echo 0)
      last=$(cat c || echo 0)
      echo "difference: $((number - last))"
      while :; do
        number=$((number + 1))
        echo $number > new; mv new a
        echo $number > new; mv new c
        sleep 0.01
      done
    '';
  };
  # It has no process while it is active.
  systemd.services.dynamic = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      DynamicUser = true;
      StateDirectory = "dynamic";
    };
    script = ''
      cd /var/lib/dynamic
      ${begin}
    '';
  };
  # systemd does not know its directory.
  systemd.services.diary = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      User = "alice";
    };
    script = ''
      cd ~/notes
      ${begin}
    '';
  };
}
