# A unit, `web`, granted its prefix and serving HTTP; what its host requires of the world; and
# the name and port it is reached at through the locket's edge.
{
  nixos = {
    locket.units.web = {
      service = "web";
      append = [ "web" ];
      read = [ "notes/shared" ];
      serves = [ "locket/http/1" ];
    };
    systemd.services.web = {
      wantedBy = [ "multi-user.target" ];
      script = "exec sleep infinity";
    };
    locket.requires = {
      names = [ "www.example.com" ];
      records = [
        {
          name = "example.com";
          type = "MX";
          value = "10 mail.example.com";
        }
      ];
      buckets.media.service = "web";
    };
    networking.firewall.allowedTCPPorts = [ 8443 ];
    networking.firewall.allowedUDPPortRanges = [
      {
        from = 60000;
        to = 60010;
      }
    ];
    locket.ingress = {
      http."www.example.com".unit = "web";
      tcp = [
        {
          name = "imap.example.com";
          port = 993;
          local = 1993;
          implicit-tls = true;
        }
      ];
    };
    locket.persistence.directories = [ "/var/lib/web" ];
  };
}
