# A mail server: the hostname `mail.example.org`, served on 25, raw, and on 443, passed through,
# from the host's 10025 and 10443, with its MX record; the unit `mail`, which loads the sealed file
# `resend-key` and the hostname's certificate and is restarted each time either is written; the
# bucket `backup` of Google Cloud's `acme`; and the oneshot `backup`, which loads the sealed file
# `backup-key` and the derived secret `backup-password`, and lists no restart.
{
  nixos =
    { config, ... }:
    {
      locket.serve."mail.example.org" = {
        tcp."25" = {
          port = 10025;
          tls = "raw";
        };
        tcp."443" = {
          port = 10443;
          tls = "passthrough";
        };
        certificate.restartUnits = [ "mail.service" ];
      };
      locket.hostnames."mail.example.org" = {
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
      locket.derivedSecrets.backup-password = { };
      systemd.services.mail = {
        wantedBy = [ "multi-user.target" ];
        script = "true";
        serviceConfig.LoadCredential = [
          "resend-key:${config.locket.secrets.resend-key.path}"
          "chain:${config.locket.serve."mail.example.org".certificate.chain}"
          "key:${config.locket.serve."mail.example.org".certificate.key}"
        ];
      };
      systemd.services.backup = {
        script = "true";
        serviceConfig = {
          Type = "oneshot";
          LoadCredential = [
            "backup-key:${config.locket.secrets.backup-key.path}"
            "backup-password:${config.locket.derivedSecrets.backup-password.path}"
          ];
        };
      };
    };
}
