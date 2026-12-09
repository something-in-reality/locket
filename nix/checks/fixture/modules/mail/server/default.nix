# A mail server: the name `mail.example.org`, served on 25 and 443 from the host's 10025 and
# 10443, with its MX record; and the unit `mail`, with a state directory, which reads the sealed
# file `resend-key`.
{
  nixos = {
    locket.network."mail.example.org" = {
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
    locket.secrets.services.mail.resend-key = true;
    systemd.services.mail = {
      script = "true";
      serviceConfig.StateDirectory = "mail";
    };
  };
}
