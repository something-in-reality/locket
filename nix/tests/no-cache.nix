# The public cache on this machine, which has no path.
{ certificates }:
{
  networking.hosts."127.0.0.1" = [ "cache.nixos.org" ];
  security.pki.certificateFiles = [ "${certificates}/minica.pem" ];
  services.nginx = {
    enable = true;
    virtualHosts."cache.nixos.org" = {
      onlySSL = true;
      sslCertificate = "${certificates}/cache.nixos.org/cert.pem";
      sslCertificateKey = "${certificates}/cache.nixos.org/key.pem";
      locations."/".return = "404";
      locations."= /nix-cache-info".return = "200 'StoreDir: /nix/store'";
    };
  };
}
