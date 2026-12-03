# lib.locket: what the locket states beside its hosts, from `configuration`, which build renders
# as TOML, the declaration tree `infrastructure` and the locket's locked flake `inputs`: the
# `locket` module of each part of the configuration's `modules`, the parts of `[locket]
# modules`, evaluated by nixpkgs' `lib.evalModules`. Its `config.dns` holds the records of the
# locket's zones that no host states, which `deploy` reads. lib.outputs calls it as the locket's
# flake's output `locket`.
{
  configuration,
  infrastructure,
  inputs,
}:
let
  inherit (inputs.nixpkgs) lib;
  inherit (lib) mkOption types;
  dns = import ./modules/dns.nix lib;
  parts = import ./parts.nix { inherit lib infrastructure; };
in
lib.evalModules {
  specialArgs = { inherit inputs; };
  modules = [
    {
      options.dns = mkOption {
        type = types.attrsOf (types.listOf (dns.record { }));
        default = { };
        example = {
          "example.com" = [
            {
              type = "AAAA";
              content = "100::";
              proxied = true;
            }
          ];
        };
        description = ''
          The records the zones hold that no host states, such as a placeholder address, by the
          name each record's `name` is relative to, as a host's `locket.dns` states its own: in
          the Cloudflare zone of `accounts/cloudflare/<zone>.toml` that contains it. Each is
          marked as the locket's by its comment, `locket <id>`. Definitions from several modules
          merge.
        '';
      };
    }
  ]
  ++ map (parts.module "locket") configuration.modules;
}
