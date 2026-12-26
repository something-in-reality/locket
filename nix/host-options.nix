# What the modules of a host state for `locket`, on NixOS and nix-darwin.
{ lib, ... }:
{
  options.services.locket = {
    addresses = lib.mkOption {
      type = lib.types.attrsOf lib.types.port;
      default = { };
      example."mail.example.org" = 8080;
      description = ''
        The addresses of the services of this host that answer HTTP, and their ports at the loopback address. They
        are reached like the addresses of apps.
      '';
    };
    records = lib.mkOption {
      type = lib.types.listOf (lib.types.attrsOf lib.types.anything);
      default = [ ];
      description = "The DNS records of the services, with the fields of Cloudflare's API. One without a `type` has the addresses of the public hosts.";
    };
  };
}
