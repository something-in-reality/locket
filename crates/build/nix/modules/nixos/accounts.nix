# What a NixOS host requires of the locket's accounts, set by its modules and merged by the module
# system: the names it answers to and the records its zones hold. They and the ports
# networking.firewall admits on every interface, each as `<port>[-<port>]/<protocol>`, are
# locket.requirements.accounts, from which `deploy` derives the accounts' objects; `provision`
# validates the records. A darwin host has none of these options.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.locket;
  inherit (config.networking) firewall;

  # A record of `base` as stated, whose `dkim` names a signing key a service of the host reads,
  # else evaluation fails.
  signed =
    base: record:
    if record.dkim != null && cfg.process.secrets.services.${record.dkim} or null != "ed25519" then
      throw "DKIM key `${record.dkim}` of record `${record.type}` of `locket.dns.\"${base}\"` is no signing key a service reads\nhelp: read it as `systemd.services.<unit>.secrets.${record.dkim} = \"ed25519\"`"
    else
      record;

  ports =
    protocol: ports: ranges:
    map (port: "${toString port}/${protocol}") ports
    ++ map (range: "${toString range.from}-${toString range.to}/${protocol}") ranges;

  dns = import ../dns.nix lib;
  inherit (dns) domain;

  # A secret's name: lowercase letters, digits, dots, dashes and underscores, from a letter or a
  # digit.
  secret = types.strMatching "[a-z0-9][a-z0-9._-]*";

  # A host's record, which may hold the public key of a signing key one of its services reads.
  record = dns.record {
    dkim = mkOption {
      type = types.nullOr secret;
      default = null;
      example = "dkim";
      description = "Of a TXT record, in place of `content`: the name of an Ed25519 signing key a service of the host reads (`systemd.services.<unit>.secrets.<name> = \"ed25519\"`), whose public key the record holds as `v=DKIM1; k=ed25519; p=<base64>` (RFC 8463). The service signs with the key at `%d/<name>`. Large receivers may not verify Ed25519 signatures, so a domain normally signs with an RSA key as well, a sealed secret and a `content` record.";
    };
  };
in
{
  options.locket = mkOption {
    type = types.submodule {
      options = {
        names = mkOption {
          type = types.listOf domain;
          default = [ ];
          example = [ "mail.example.com" ];
          description = ''
            The names the host answers to. Each is one address record of the host's public
            address as its provider reports it, an A record of an IPv4 address or an AAAA record
            of an IPv6 one, in the Cloudflare zone of `accounts/cloudflare/<zone>.toml` that
            contains the name; a name in no declared zone fails `deploy`. Only a cloud host has
            a public address its provider reports: on any other host a name fails `deploy`. A
            name belongs to one host: another host naming it, or an A, AAAA or CNAME record at it
            from any `locket.dns`, fails `deploy`, naming both.

            `locket diff` lists each record with the host it comes from; one whose address
            exists only once `deploy` reserves it is listed pending and made by the same
            `deploy`. Removing a name removes its records.
          '';
        };
        dns = mkOption {
          type = types.attrsOf (types.listOf record);
          default = { };
          example = {
            "example.com" = [
              {
                type = "MX";
                content = "mail.example.com";
                priority = 10;
              }
              {
                type = "TXT";
                name = "_dmarc";
                content = "v=DMARC1; p=quarantine";
              }
              {
                type = "TXT";
                name = "mail._domainkey";
                dkim = "dkim";
              }
            ];
          };
          description = ''
            The records the zones hold for the host, by the name each record's `name` is
            relative to: a zone or a name within one, in the Cloudflare zone of
            `accounts/cloudflare/<zone>.toml` that contains it; a name in no declared zone fails
            `deploy`. Definitions from several modules merge.

            Each record is marked as the locket's and the host's by its comment, `locket <id>
            <host>`, which Cloudflare holds to 100 characters, so a host whose name is over 40
            characters fails `deploy`. A zone holds what its locket's hosts and modules state
            alone: a record nothing states is removed, and records another locket of a chain
            marks are left to it. A record that uses no host's name, such as a placeholder
            address, is stated in the `locket.dns` of a module `[locket] modules` lists. One
            record, or one name's CNAME, from two sources, two hosts, a host and the locket, or
            one host twice, fails `deploy`, naming both; one locket's `deploy` does not see
            another's records, so a record two lockets of a chain declare is not caught.
            `locket diff` lists each record with the host it comes from, and removing it removes
            the record.
          '';
        };
        requirements = mkOption {
          type = types.submodule {
            options.accounts = import ../configured.nix (mkOption {
              type = types.attrsOf types.anything;
              description = "What the host requires of the accounts: the names it answers to, the records its zones hold, and each port its firewall admits.";
            });
          };
        };
      };
    };
  };

  config.locket.requirements.accounts = {
    inherit (cfg) names;
    dns = lib.mapAttrs (base: map (signed base)) cfg.dns;
    ports =
      ports "tcp" firewall.allowedTCPPorts firewall.allowedTCPPortRanges
      ++ ports "udp" firewall.allowedUDPPorts firewall.allowedUDPPortRanges;
  };
}
