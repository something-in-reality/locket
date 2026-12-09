# The one part of the fixture locket's module `base`: a NixOS host that admits TCP port 22, with the
# user `alice`, who reads the secret `token`, and the unit `mail`, which reads the secret
# `resend-key`; and each class's state version.
{
  nixos =
    { lib, ... }:
    {
      networking.firewall.allowedTCPPorts = [ 22 ];
      system.stateVersion = lib.trivial.release;
      locket.users = [ "alice" ];
      locket.secrets.token = true;
      systemd.services.mail.secrets.resend-key = true;
    };
  darwin.system.stateVersion = 6;
}
