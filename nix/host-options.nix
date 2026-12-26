# What the modules of a host state for `locket`, on NixOS and nix-darwin.
{ lib, ... }:
let
  list =
    description:
    lib.mkOption {
      inherit description;
      type = lib.types.listOf lib.types.str;
      default = [ ];
    };
in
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
    state = list "The directories that the configuration and the log can't reproduce. The backup contains them.";
    exclude = list "The patterns of restic for files in these directories that the backup does not contain.";
  };
}
