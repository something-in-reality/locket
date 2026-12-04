# locket.requires: what a host, or the locket beside its hosts, needs from outside the locket; and
# locket.requirements, what provider::Requirements reads of it: its names, records and buckets,
# and on a NixOS host the ports `networking.firewall` admits from anywhere. A record's value is its
# text or the public key of a host's `ed25519` secret, which lib.locket, of no host, refuses.
# Definitions from several modules merge. Imported by lib.locket, which has no firewall, and by
# each class's modules.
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
  # Each port of `ports` as the range of itself, then each range of `ranges`, as Rust's
  # `RangeInclusive` reads one.
  ranges =
    ports: ranges:
    map (port: {
      start = port;
      end = port;
    }) ports
    ++ map (range: {
      start = range.from;
      end = range.to;
    }) ranges;
  admits = lib.hasAttrByPath [ "networking" "firewall" "allowedTCPPorts" ] options;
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
              description = "The record's owner name.";
            };
            type = mkOption {
              type = types.enum [
                "A"
                "AAAA"
                "CNAME"
                "MX"
                "TXT"
                "SRV"
                "CAA"
              ];
              description = "The record's type.";
            };
            value = mkOption {
              type = types.either types.str (
                types.submodule {
                  options.public-key = mkOption {
                    type = types.str;
                    description = "The name of the `ed25519` secret of a service of the host whose public key the record publishes, as a DKIM record does.";
                  };
                }
              );
              description = "The record's data in its type's presentation format, an MX record's `10 mail.example.com`; or `{ public-key = \"<secret>\"; }`.";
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
          options.services = mkOption {
            type = types.listOf types.str;
            example = [
              "rustic-backup"
              "rustic-check"
              "rustic-restore@"
            ];
            description = "The systemd services that write the bucket, each given the identity the provider grants it to; a template's name ends in `@`.";
          };
          options.every = mkOption {
            type = types.nullOr types.str;
            default = null;
            example = "1d";
            description = "How often the services write a snapshot to the bucket, in jiff's friendly format with days of 24 hours, which the provider notes the bucket late against; null for none.";
          };
        }
      );
      default = { };
      example = {
        media.services = [ "web" ];
      };
      description = "The object storage the host's services write, by name.";
    };
  };

  options.locket.requirements = mkOption {
    type = types.attrsOf types.anything;
    readOnly = true;
    internal = true;
    description = "What the host requires of the world, as provider::Requirements reads it; each field absent when empty.";
    default =
      lib.filterAttrs (_: value: value != [ ] && value != { }) {
        names = lib.unique cfg.names;
        records = map (
          record:
          if record.value ? public-key && !(options.locket ? opened) then
            throw "unsupported record `${record.type} ${record.name}` of the locket publishing the key of `${record.value.public-key}`: a signing key is a host's\nhelp: state the record in the module of the host whose service reads the key"
          else
            record
        ) (lib.unique cfg.records);
        buckets = lib.mapAttrs (_: lib.filterAttrs (_: value: value != null)) cfg.buckets;
      }
      // lib.optionalAttrs admits (
        lib.filterAttrs (_: value: value != { }) {
          ports = lib.filterAttrs (_: value: value != [ ]) {
            tcp = ranges firewall.allowedTCPPorts firewall.allowedTCPPortRanges;
            udp = ranges firewall.allowedUDPPorts firewall.allowedUDPPortRanges;
          };
        }
      );
  };
}
