# A mail server: the hostname `mail.example.org`, served on 25 and 443 from the host's 10025 and
# 10443, with its MX record; the unit `mail`, which loads the sealed file `resend-key` and is
# restarted each time it is written; the bucket `backup` of Google Cloud's `acme`; and the oneshot
# `backup`, which loads the sealed file `backup-key` and lists no restart.
{
  nixos =
    { config, ... }:
    {
      locket.hostnames."mail.example.org" = {
        ports = {
          "25" = 10025;
          "443" = 10443;
        };
        records = [
          {
            type = "MX";
            value = "10 mail.example.org";
          }
        ];
      };
      locket.buckets.backup = {
        vendor = "google-cloud";
        account = "acme";
      };
      locket.secrets = {
        resend-key.restartUnits = [ "mail.service" ];
        backup-key = { };
      };
      systemd.services.mail = {
        wantedBy = [ "multi-user.target" ];
        script = "true";
        serviceConfig.LoadCredential = [ "resend-key:${config.locket.secrets.resend-key.path}" ];
      };
      systemd.services.backup = {
        script = "true";
        serviceConfig = {
          Type = "oneshot";
          LoadCredential = [ "backup-key:${config.locket.secrets.backup-key.path}" ];
        };
      };
    };
}
