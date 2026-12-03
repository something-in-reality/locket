# What a NixOS host requires of the locket's accounts, set by its modules and merged by the module
# system: the names it answers to, the records its zones hold, the Resend domains it sends from,
# and the Cloud Storage buckets it writes to. They and the ports networking.firewall admits on
# every interface, each as `<port>[-<port>]/<protocol>`, are locket.requirements.accounts, from
# which `deploy` derives the accounts' resources; `provision` validates the records. A darwin
# host has none of these options.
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

  # A domain's sender as stated, its key the own sealed secret of a module the host lists, else
  # evaluation fails.
  sender =
    domain: sender:
    if cfg.readable.services ? ${sender.key} then
      sender
    else
      throw "Resend key `${sender.key}` of `locket.resend.\"${domain}\"` not found in any module of the host\nhelp: seal it with `locket seal modules/<module>/<part>/secrets/${sender.key}.secret`";

  # The number of `project`, the project of bucket `bucket`, as its account file states it, else
  # evaluation fails.
  number =
    bucket: project:
    cfg.google-cloud.${project}.number
      or (throw "unknown project `${project}` of bucket `${bucket}` of host `${toString cfg.name}`\nhelp: declare it as `accounts/google-cloud/${project}.toml`, with its `number`");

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
        buckets = mkOption {
          type = types.attrsOf (
            types.submodule (
              { name, config, ... }:
              {
                options = {
                  project = mkOption {
                    type = types.str;
                    example = "acme-infra";
                    description = "The Google Cloud project that holds the bucket, declared as `accounts/google-cloud/<project>.toml`.";
                  };
                  every = mkOption {
                    type = types.str;
                    example = "1d";
                    description = "How often the host writes a snapshot to the bucket, a span in jiff's friendly format with days of 24 hours. `locket diff` notes a bucket whose newest snapshot is older than twice this.";
                  };
                  bucket = mkOption {
                    type = types.str;
                    readOnly = true;
                    default = "${config.project}-${cfg.membership.name}-${cfg.name}-${name}";
                    defaultText = "<project>-<locket>-<host>-<name>";
                    description = "The bucket's name in Cloud Storage.";
                  };
                  subject = mkOption {
                    type = types.str;
                    readOnly = true;
                    default = "${cfg.name}-${name}";
                    defaultText = "<host>-<name>";
                    description = "The subject of the host's tokens of the bucket, and the id of the bucket's provider.";
                  };
                  audience = mkOption {
                    type = types.str;
                    readOnly = true;
                    default = "//iam.googleapis.com/projects/${toString (number name config.project)}/locations/global/workloadIdentityPools/locket-${cfg.membership.name}/providers/${config.subject}";
                    defaultText = "//iam.googleapis.com/projects/<number>/locations/global/workloadIdentityPools/locket-<locket>/providers/<subject>";
                    description = "The audience of the host's tokens of the bucket: the full name of its provider, as Google's Security Token Service takes it, which names the project by the number its account file states.";
                  };
                };
              }
            )
          );
          default = { };
          example = {
            backup = {
              project = "acme-infra";
              every = "1d";
            };
          };
          description = ''
            The Cloud Storage buckets the host writes to, by a name of the host's own: lower-case
            letters, digits and dashes. `deploy` holds each in its project, with uniform
            access, public access prevented and deleted objects restorable for 90 days, in the
            host's region when it is a cloud host of the project and otherwise in the region of
            the project's first cloud host; a project with neither fails `deploy`. A bucket is
            the host's alone, and `deploy` never removes one: a bucket no host states any longer
            stays, and `locket diff` notes it.

            The bucket's one member is the federated principal of `subject` in the locket's
            workload identity pool `locket-<locket>`, whose provider `subject` admits a token of
            that subject signed by the host's P-256 key of the bucket's name: what writes to the
            bucket reads that key as its secret `"p256"` of the bucket's name, and signs a token
            for `audience` with `locket token`, valid for an hour, which Google's Security Token
            Service exchanges for an access token.

            The bucket holds a restic repository, its snapshots under `snapshots/`: `locket diff`
            notes a bucket with no snapshot, or whose newest is older than twice `every`.
          '';
        };
        requirements = mkOption {
          type = types.submodule {
            options.accounts = import ../configured.nix (mkOption {
              type = types.attrsOf types.anything;
              description = "What the host requires of the accounts: the names it answers to, the records its zones hold, each port its firewall admits, the Resend domains it sends from, and the buckets it writes to.";
            });
          };
        };
      };
    };
  };

  config.locket.requirements.accounts = {
    inherit (cfg) names;
    resend = lib.mapAttrs sender cfg.resend;
    buckets = lib.mapAttrs (_: bucket: { inherit (bucket) project every; }) cfg.buckets;
    dns = lib.mapAttrs (base: map (signed base)) cfg.dns;
    ports =
      ports "tcp" firewall.allowedTCPPorts firewall.allowedTCPPortRanges
      ++ ports "udp" firewall.allowedUDPPorts firewall.allowedUDPPortRanges;
  };
}
