# A mail server: the hostname `mail.example.org`, served on 25, raw, and on 443, passed through, from the
# host's 10025 and 10443, with its MX record; the unit `mail`, which loads a sealed file from memory,
# another from its place in /etc, and the hostname's certificate; and the oneshot `backup`, which loads a
# sealed file and the token for the locket's storage.
{ config, ... }:
let
  inherit (config.locket.serve."mail.example.org") certificate;
in
{
  locket.serve."mail.example.org".tcp = {
    "25" = {
      port = 10025;
      tls = "raw";
      proxy = true;
    };
    "443" = {
      port = 10443;
      tls = "passthrough";
    };
  };
  locket.records."mail.example.org".MX = [ "10 mail.example.org" ];
  systemd.services.mail = {
    wantedBy = [ "multi-user.target" ];
    script = "true";
    serviceConfig = {
      StateDirectory = "mail/queue";
      LoadCredential = [
        "resend-key:/run/secrets/resend-key"
        "admin-key:/etc/mail/admin-key"
        "chain:${certificate.chain}"
        "key:${certificate.key}"
      ];
    };
  };
  systemd.services.backup = {
    script = "true";
    serviceConfig = {
      Type = "oneshot";
      DynamicUser = true;
      StateDirectory = "backup";
      LoadCredential = [
        "backup-key:/run/secrets/backup-key"
        "token:/run/secrets/storage/token"
      ];
    };
  };
}
