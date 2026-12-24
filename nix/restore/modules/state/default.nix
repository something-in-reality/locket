# What the host keeps: folders of a home, and the state of a service, which notes at each start what it finds there.
{
  locket.state = [
    "~/notes"
    "~/.config"
    "!~/downloads"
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
}
