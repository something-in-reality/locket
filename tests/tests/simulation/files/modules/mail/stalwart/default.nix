{
  nixos = { config, ... }: {
    services.stalwart-mail.enable = true;
    # The edge forwards each public port of the hostname to the port of this host Stalwart listens
    # on; the simulation states the public ports its test chooses in place of 25 and 993.
    locket.hostnames."mail.example.org" = {
      ports = {
        "25" = 10025;
        "993" = 10993;
      };
      records = [
        {
          type = "MX";
          value = "10 mail.example.org";
        }
      ];
    };
    locket.secrets.services.stalwart-mail."resend-key" = true;
  };
}
