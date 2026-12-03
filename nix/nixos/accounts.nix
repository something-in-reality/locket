# What a NixOS host requires of the locket's accounts, set by its modules and merged by the module
# system: the names it answers to, the records its zones hold, and the Resend domains it sends
# from. compose reads them, with the ports networking.firewall admits, into
# locket.requirements.accounts, and `deploy` derives the accounts' resources from them. A darwin
# host has none of these options.
{ lib, ... }:
let
  inherit (lib) mkOption types;

  # A DNS name: labels joined by dots, without a trailing dot.
  domain = types.strMatching "[^.[:space:]]+(\\.[^.[:space:]]+)*";

  # A secret's name: lowercase letters, digits, dots, dashes and underscores, from a letter or a
  # digit.
  secret = types.strMatching "[a-z0-9][a-z0-9._-]*";

  record = types.submodule {
    options = {
      type = mkOption {
        type = types.enum [
          "A"
          "AAAA"
          "CNAME"
          "MX"
          "TXT"
        ];
        description = "The record's type.";
      };
      name = mkOption {
        type = types.nullOr domain;
        default = null;
        example = "_dmarc";
        description = "The record's name, relative to the name it is listed under; null for that name itself.";
      };
      content = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "The record's content: an address, a host name, or a TXT record's text; null for a DKIM record, which states `dkim`.";
      };
      dkim = mkOption {
        type = types.nullOr secret;
        default = null;
        example = "dkim";
        description = "Of a TXT record, in place of `content`: the name of an Ed25519 signing key a service of the host reads (`systemd.services.<unit>.secrets.<name> = \"ed25519\"`), whose public key the record holds as `v=DKIM1; k=ed25519; p=<base64>` (RFC 8463). The service signs with the key at `%d/<name>`. Large receivers may not verify Ed25519 signatures, so a domain normally signs with an RSA key as well, a sealed secret and a `content` record.";
      };
      priority = mkOption {
        type = types.nullOr (types.ints.between 0 65535);
        default = null;
        description = "An MX record's priority.";
      };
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
            from a zone's files or `locket.dns`, fails `deploy`, naming both.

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

            Each record joins the records of its zone's files, marked as the locket's and the
            host's by its comment, `locket <id> <host>`, which Cloudflare holds to 100
            characters, so a host whose name is over 40 characters fails `deploy`. A zone is held
            to its files and to its locket's hosts, and records another locket of a chain marks
            are left to it. One record from two sources, two hosts, a host and a zone's file, or
            one host twice, fails `deploy`, naming both; one locket's `deploy` does not see
            another's records, so a record two lockets of a chain declare is not caught.
            `locket diff` lists each record with the host it comes from, and removing it removes
            the record.
          '';
        };
        resend = mkOption {
          type = types.attrsOf (
            types.submodule {
              options = {
                region = mkOption {
                  type = types.enum [
                    "us-east-1"
                    "eu-west-1"
                    "sa-east-1"
                    "ap-northeast-1"
                  ];
                  description = "The region Resend sends the domain's mail from; a change of it replaces the domain, whose DKIM key is then new.";
                };
                key = mkOption {
                  type = secret;
                  example = "resend-key";
                  description = "The name of the sealed secret that holds the Resend API key, with full access: the own `modules/<module>/<part>/secrets/<key>.secret` of one module the host lists. A service of the host that sends through Resend reads it as `systemd.services.<unit>.secrets.<key> = \"sealed\"`.";
                };
              };
            }
          );
          default = { };
          example = {
            "example.com" = {
              region = "ap-northeast-1";
              key = "resend-key";
            };
          };
          description = ''
            The Resend domains the host sends from. `deploy` opens each domain's key with the
            locket's key and holds the domain at Resend, verified, in its region, and the records
            Resend requires of it in the Cloudflare zone that contains it, marked as the host's
            as `locket.dns` records are; a domain in no declared zone fails `deploy`, and so do
            one two hosts declare and one below its zone's apex, whose record names Resend's
            documentation leaves unstated. A new domain's records exist once Resend creates it:
            `locket diff` lists them pending, and the same `deploy` makes them.

            A domain a host no longer declares is removed with its records. `deploy` finds it
            in the system the log's newest declaration names for the host, whose closure holds
            the key rekeyed for the host: where the machine running `deploy` holds no such
            system, or the key does not open, the domain is not seen and stays at Resend.

            A Resend domain carries no mark of the locket that declares it, so two lockets that
            share one Resend team remove each other's domains.
          '';
        };
      };
    };
  };
}
