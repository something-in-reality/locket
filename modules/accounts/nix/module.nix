# locket.google-cloud: the Google Cloud project that holds the buckets a host requires
# (`locket.requires.buckets`), and what each service that writes one needs in its environment to
# write it through workload identity federation. Inert until `project` is set.
#
# Each bucket `<name>` is `<project>-<locket>-<host>-<name>`, its one member the federated principal
# of the subject `<host>-<name>` of the locket's workload identity pool `locket-<locket>`, whose
# provider of that id admits a token signed by the host's P-256 key of the bucket's name. The
# service takes that key as its secret `"p256"` `<name>`, and its environment names a credential of
# type `external_account` whose executable, `locket-token`, signs a token for the provider's full
# name, which Google's Security Token Service exchanges for an access token.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket.google-cloud;
  host = config.locket.name;
  locket = config.locket.membership.name;
  requires = config.locket.requires.buckets;
  facts = name: rec {
    bucket = "${cfg.project}-${locket}-${host}-${name}";
    subject = "${host}-${name}";
    audience = "//iam.googleapis.com/projects/${toString cfg.number}/locations/global/workloadIdentityPools/locket-${locket}/providers/${subject}";
  };
  credential =
    name: bucket:
    pkgs.writeText "${bucket.subject}.json" (
      builtins.toJSON {
        type = "external_account";
        inherit (bucket) audience;
        subject_token_type = "urn:ietf:params:oauth:token-type:jwt";
        token_url = "https://sts.googleapis.com/v1/token";
        credential_source.executable = {
          command = "${lib.getExe' cfg.token "locket-token"} ${name} ${bucket.subject} ${bucket.audience}";
          timeout_millis = 5000;
        };
      }
    );
  services = lib.mapAttrsToList (_: bucket: bucket.service) requires;
in
{
  options.locket.google-cloud = {
    project = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "acme-infra";
      description = "The project that holds the host's buckets: the project of `[locket] bucket = { google-cloud = { project } }`, or else the one project of `accounts/google-cloud/`.";
    };
    number = mkOption {
      type = types.ints.positive;
      example = 655223258506;
      description = "The project's number, as `accounts/google-cloud/<project>.toml` states it, which a token's audience names.";
    };
    token = mkOption {
      type = types.package;
      description = "The package of `locket-token`, the accounts module's signer of a bucket's tokens.";
    };
    buckets = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            bucket = mkOption {
              type = types.str;
              description = "The bucket's name in Cloud Storage, `<project>-<locket>-<host>-<name>`.";
            };
            subject = mkOption {
              type = types.str;
              description = "The subject of the host's tokens of the bucket, and the id of its provider, `<host>-<name>`.";
            };
            audience = mkOption {
              type = types.str;
              description = "The audience of the host's tokens of the bucket: its provider's full name, as Google's Security Token Service takes it.";
            };
          };
        }
      );
      readOnly = true;
      default = lib.mapAttrs (name: _: facts name) requires;
      defaultText = "each bucket of `locket.requires.buckets`, by name";
      description = "Each bucket the host requires, as Google Cloud names it.";
    };
  };

  config = lib.mkIf (cfg.project != null) {
    assertions = [
      {
        assertion = lib.length services == lib.length (lib.unique services);
        message = "a service writes one bucket of `locket.requires.buckets`";
      }
    ];
    systemd.services = lib.mapAttrs' (
      name: required:
      lib.nameValuePair required.service {
        secrets.${name} = "p256";
        environment = {
          GOOGLE_APPLICATION_CREDENTIALS = toString (credential name cfg.buckets.${name});
          GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES = "1";
          GOOGLE_CLOUD_PROJECT = cfg.project;
        };
      }
    ) requires;
  };
}
