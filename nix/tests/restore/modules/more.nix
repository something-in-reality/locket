# The system `after` with one more directory of state.
{
  imports = [ ./after.nix ];
  services.locket.state = [ "/srv/music" ];
  systemd.tmpfiles.rules = [ "d /srv/music 0750 alice users" ];
}
