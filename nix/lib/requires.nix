# locket.requires: what a host requires of the accounts beside its machine, which its modules
# state; and locket.requirements, what `deploy` reads of it: its names, records and buckets, the
# ports its firewall admits from anywhere, `tcp` and `udp`, each range of `networking.firewall` as
# its ports, in order, and `secrets`, the secrets it reads (`locket.opened`, secrets.nix). A system
# with no `networking.firewall` admits none, and one with no `locket.opened` reads none.
# Definitions from several modules merge.
{
  config,
  lib,
  options,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket.requires;
  firewall = config.networking.firewall;
  admits = lib.hasAttrByPath [ "networking" "firewall" "allowedTCPPorts" ] options;
  # `ports` and each port of each range of `ranges`, once each, in order.
  ported =
    ports: ranges:
    lib.sort lib.lessThan (
      lib.unique (ports ++ lib.concatMap (range: lib.range range.from range.to) ranges)
    );
in
{
  options.locket.requires = {
    names = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "mail.example.com" ];
      description = "The DNS names that resolve to the host's addresses.";
    };
    records = mkOption {
      type = types.listOf (
        types.submodule {
          options = {
            name = mkOption {
              type = types.str;
              description = "The record's owner name, with no trailing dot.";
            };
            type = mkOption {
              type = types.enum [
                "A"
                "AAAA"
                "CAA"
                "CNAME"
                "MX"
                "NS"
                "SRV"
                "TLSA"
                "TXT"
              ];
              description = "The record's type.";
            };
            value = mkOption {
              type = types.str;
              description = "The record's data in its type's presentation format: an MX record's `10 mail.example.com`.";
            };
          };
        }
      );
      default = [ ];
      description = "The DNS records the host needs beside the addresses of its names.";
    };
    buckets = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            provider = mkOption {
              type = types.str;
              example = "google-cloud";
              description = "The component that makes the bucket.";
            };
            settings = mkOption {
              type = types.attrsOf types.str;
              default = { };
              description = "The provider's settings for the bucket.";
            };
          };
        }
      );
      default = { };
      example = {
        backup.provider = "google-cloud";
      };
      description = "The buckets of object storage the host writes, by name.";
    };
  };

  options.locket.requirements = mkOption {
    type = types.attrsOf types.anything;
    readOnly = true;
    internal = true;
    description = "What `deploy` reads of the host's requirements.";
    default = {
      names = lib.unique cfg.names;
      records = lib.unique (map (record: { inherit (record) name type value; }) cfg.records);
      buckets = lib.mapAttrs (_: bucket: { inherit (bucket) provider settings; }) cfg.buckets;
      tcp = if admits then ported firewall.allowedTCPPorts firewall.allowedTCPPortRanges else [ ];
      udp = if admits then ported firewall.allowedUDPPorts firewall.allowedUDPPortRanges else [ ];
      secrets =
        config.locket.opened or {
          services = [ ];
          users = { };
        };
    };
  };
}
