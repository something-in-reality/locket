# The internet of the test: the public cache, which has `paths`, the service that sends emails, and the API of
# Cloudflare.
{ certificates, paths }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  # Writes each request to a line of `/tmp/emails`.
  emails = pkgs.writers.writePython3 "emails" { flakeIgnore = [ "E501" ]; } ''
    import json
    from http.server import BaseHTTPRequestHandler, HTTPServer


    class Emails(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            email = {"path": self.path, "headers": dict(self.headers), "body": json.loads(body)}
            with open("/tmp/emails", "a") as file:
                print(json.dumps(email), file=file)
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{"id": "1"}')


    HTTPServer(("127.0.0.1", 8080), Emails).serve_forever()
  '';
  cloudflare = pkgs.writers.writePython3 "cloudflare" { flakeIgnore = [ "E501" ]; } (
    builtins.readFile ./cloudflare.py
  );
  proxy = name: to: {
    onlySSL = true;
    sslCertificate = "${certificates}/${name}/cert.pem";
    sslCertificateKey = "${certificates}/${name}/key.pem";
    locations."/".proxyPass = to;
  };
in
{
  virtualisation.additionalPaths = paths;
  services.harmonia.cache.enable = true;
  systemd.services.emails = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig.ExecStart = emails;
  };
  systemd.services.cloudflare = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig.ExecStart = cloudflare;
  };
  services.nginx = {
    enable = true;
    recommendedProxySettings = true;
    virtualHosts = lib.mapAttrs proxy {
      "cache.nixos.org" = "http://127.0.0.1:5000";
      "api.cloudflare.com" = "http://127.0.0.1:8081";
      "api.resend.com" = "http://127.0.0.1:8080";
    };
  };
  # The network of a machine that starts from the image.
  services.dnsmasq = {
    enable = true;
    settings = {
      interface = "eth1";
      dhcp-range = "192.168.1.100,192.168.1.200";
      no-resolv = true;
      # `address` answers with the IPv4 address, and `local` that there is no other.
      local = "/cache.nixos.org/";
      address = "/cache.nixos.org/${config.networking.primaryIPAddress}";
    };
  };
  # This machine can use the cache, too.
  networking.hosts.${config.networking.primaryIPAddress} = [ "cache.nixos.org" ];
  security.pki.certificateFiles = [ "${certificates}/minica.pem" ];
  networking.firewall.enable = false;
}
