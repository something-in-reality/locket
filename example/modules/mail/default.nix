# A mail server that sends through a relay, whose password is `relay.secret`. The password of its administrator is
# `locket secret read modules/mail/admin.secret`.
{
  # The proxy answers the challenges from the directory `webroot`.
  security.acme = {
    acceptTerms = true;
    defaults.email = "alice@example.org";
    certs."mail.example.org" = {
      webroot = "/var/lib/acme/acme-challenge";
      postRun = "systemctl restart stalwart";
    };
  };

  services.locket.addresses."mail.example.org" = 8080;
  services.locket.records = [
    { name = "mail.example.org"; }
    {
      name = "example.org";
      type = "MX";
      content = "mail.example.org";
      priority = 10;
    }
  ];

  services.locket.secrets."mail/admin".generated = 1;
  services.locket.state = [ "/var/lib/stalwart" ];

  services.stalwart = {
    enable = true;
    stateVersion = "27.05";
    credentials = {
      admin = "/run/secrets/mail/admin";
      relay = "/run/secrets/mail/relay";
      certificate = "/var/lib/acme/mail.example.org/fullchain.pem";
      key = "/var/lib/acme/mail.example.org/key.pem";
    };
    settings = {
      server.hostname = "mail.example.org";
      authentication.fallback-admin = {
        user = "admin";
        secret = "%{file:/run/credentials/stalwart.service/admin}%";
      };
      certificate.default = {
        cert = "%{file:/run/credentials/stalwart.service/certificate}%";
        private-key = "%{file:/run/credentials/stalwart.service/key}%";
        default = true;
      };
      server.listener.smtp = {
        bind = [ "[::]:25" ];
        protocol = "smtp";
      };
      server.listener.http = {
        bind = [ "127.0.0.1:8080" ];
        protocol = "http";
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
