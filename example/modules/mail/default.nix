# Sends the mail of the host through a relay.
{
  programs.msmtp = {
    enable = true;
    accounts.default = {
      auth = true;
      tls = true;
      host = "smtp.example.org";
      from = "server@example.org";
      user = "server";
      passwordeval = "cat /run/secrets/mail/relay";
    };
  };
}
