# What the host keeps: folders of a home, a folder on a disk of its own, one with such a disk in it (restore.nix), and
# the state of a service, which notes at each start what it finds there.
# Another service notes the secret that it reads. The test seals its value on the machine, in place of the empty file here.
{
  locket.state = [
    "~/notes"
    "~/.config"
    "!~/downloads"
    "/srv/photos"
    "/srv/library"
  ];

  systemd.services.diary = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      StateDirectory = "diary";
    };
    script = "ls -A /var/lib/diary > /run/diary-found";
  };

  systemd.services.reader = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      LoadCredential = "key:/run/secrets/key";
    };
    script = "cp $CREDENTIALS_DIRECTORY/key /run/reader-found";
  };
}
