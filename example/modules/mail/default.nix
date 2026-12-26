# A mail server that sends through a relay, whose password is `relay.secret`.
{
  services.stalwart = {
    enable = true;
    stateVersion = "27.05";
    credentials.relay = "/run/secrets/mail/relay";
    settings = {
      server.hostname = "mail.example.org";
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
