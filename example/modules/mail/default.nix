# A mail server that sends through a relay, whose password is `relay.secret`.
let
  certificate = "/run/certificates/mail.example.org";
in
{
  services.locketd.certificates = [ "mail.example.org" ];
  locket.records = [
    { name = "mail.example.org"; }
    {
      name = "example.org";
      type = "MX";
      content = "mail.example.org";
      priority = 10;
    }
  ];

  # Starts the server when its certificate has been issued, and again when it has been renewed.
  systemd.services.stalwart.unitConfig.ConditionPathExists = certificate;
  systemd.paths.certificate = {
    wantedBy = [ "multi-user.target" ];
    pathConfig.PathChanged = certificate;
  };
  systemd.services.certificate = {
    serviceConfig.Type = "oneshot";
    script = "systemctl restart stalwart";
  };

  services.stalwart = {
    enable = true;
    stateVersion = "27.05";
    credentials = {
      relay = "/run/secrets/mail/relay";
      inherit certificate;
    };
    settings = {
      server.hostname = "mail.example.org";
      certificate.default = {
        cert = "%{file:/run/credentials/stalwart.service/certificate}%";
        private-key = "%{file:/run/credentials/stalwart.service/certificate}%";
        default = true;
      };
      server.listener.smtp = {
        bind = [ "[::]:25" ];
        protocol = "smtp";
      };
      queue.strategy.route = [ { "else" = "'relay'"; } ];
      queue.route.relay = {
        type = "relay";
        address = "smtp.example.org";
        port = 465;
        protocol = "smtp";
        tls.implicit = true;
        auth = {
          username = "example";
          secret = "%{file:/run/credentials/stalwart.service/relay}%";
        };
      };
    };
  };
}
