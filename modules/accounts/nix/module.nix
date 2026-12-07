# locket.google-cloud: the Google Cloud project that holds the buckets a host requires
# (`locket.requires.buckets`), and what each service that writes one needs in its environment to
# write it through workload identity federation. The project is the one the host's machine of kind
# `google-cloud` runs in, or else the one the locket's machines of that kind run in, read through
# `systems`, as the accounts module places the bucket; with none, or several, the module is inert.
#
# Each bucket `<name>` is `<project>-<locket>-<host>-<name>`, its one member the federated principal
# of the subject `<host>-<name>` of the locket's workload identity pool `locket-<locket>`, whose
# provider of that id admits a token signed by the host's P-256 key of the bucket's name. The unit
# `locket-token-<name>` takes that key as its secret `"p256"` `<name>` and writes with
# `locket-token` a token for the provider's full name at `/run/locket-token/<name>`, readable by
# root alone; its timer writes it again every half of the token's hour, so the file always holds a
# token valid for at least half an hour. Each of the bucket's services runs after that unit, and its
# environment names a credential of type `external_account` sourced from that file, which Google's
# Security Token Service exchanges for an access token, reading the file again at each exchange.
# The project's number, which that name holds, is read from the project's file,
# `accounts/google-cloud/<project>.toml`.
{
  config,
  lib,
  pkgs,
  utils,
  inputs,
  accounts,
  systems,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket.google-cloud;
  machine =
    system: (if system.locket.machine == null then { } else system.locket.machine).google-cloud or null;
  own = machine config;
  projects = lib.unique (
    lib.concatMap (
      system:
      let
        found = machine system.config;
      in
      lib.optional (found != null) found.project
    ) (lib.attrValues systems)
  );
  project =
    if own != null then
      own.project
    else if lib.length projects == 1 then
      lib.head projects
    else
      null;
  file = "${accounts}/google-cloud/${project}.toml";
  number =
    if builtins.pathExists file then
      (builtins.fromTOML (builtins.readFile file)).number
    else
      throw "unknown project `${project}` of the host's buckets\nhelp: declare it as `accounts/google-cloud/${project}.toml`";
  host = config.locket.name;
  locket = config.locket.membership.name;
  requires = config.locket.requires.buckets;
  facts = name: rec {
    bucket = "${project}-${locket}-${host}-${name}";
    subject = "${host}-${name}";
    audience = "//iam.googleapis.com/projects/${toString cfg.number}/locations/global/workloadIdentityPools/locket-${locket}/providers/${subject}";
  };
  token = name: "/run/locket-token/${name}";
  credential =
    name: bucket:
    pkgs.writeText "${bucket.subject}.json" (
      builtins.toJSON {
        type = "external_account";
        inherit (bucket) audience;
        subject_token_type = "urn:ietf:params:oauth:token-type:jwt";
        token_url = "https://sts.googleapis.com/v1/token";
        credential_source.file = token name;
      }
    );
  services = lib.concatMap (bucket: bucket.services) (lib.attrValues requires);
in
{
  options.locket.google-cloud = {
    project = mkOption {
      type = types.nullOr types.str;
      readOnly = true;
      default = project;
      defaultText = "the project of the host's machine of kind `google-cloud`, or else the one project of the locket's machines of that kind";
      description = "The project that holds the host's buckets.";
    };
    number = mkOption {
      type = types.ints.positive;
      readOnly = true;
      default = number;
      defaultText = "`number` of `accounts/google-cloud/<project>.toml`";
      description = "The project's number, which a token's audience names.";
    };
    token = mkOption {
      type = types.package;
      default = inputs.locket.packages.${pkgs.stdenv.hostPlatform.system}.locket-token;
      defaultText = lib.literalExpression "inputs.locket.packages.\${pkgs.stdenv.hostPlatform.system}.locket-token";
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

  config = lib.mkIf (cfg.project != null && requires != { }) {
    assertions = [
      {
        assertion = lib.length services == lib.length (lib.unique services);
        message = "a service writes one bucket of `locket.requires.buckets`";
      }
    ];
    systemd.services = lib.mkMerge [
      (lib.mapAttrs' (
        name: _:
        lib.nameValuePair "locket-token-${name}" {
          description = "locket's token of the bucket ${name}";
          secrets.${name} = "p256";
          serviceConfig = {
            Type = "oneshot";
            RuntimeDirectory = "locket-token";
            RuntimeDirectoryMode = "0700";
            RuntimeDirectoryPreserve = true;
            ExecStart = utils.escapeSystemdExecArgs [
              (lib.getExe' cfg.token "locket-token")
              name
              cfg.buckets.${name}.subject
              cfg.buckets.${name}.audience
              (token name)
            ];
          };
        }
      ) requires)
      (lib.listToAttrs (
        lib.concatLists (
          lib.mapAttrsToList (
            name: required:
            map (
              service:
              lib.nameValuePair service {
                wants = [ "locket-token-${name}.service" ];
                after = [ "locket-token-${name}.service" ];
                environment = {
                  GOOGLE_APPLICATION_CREDENTIALS = toString (credential name cfg.buckets.${name});
                  GOOGLE_CLOUD_PROJECT = cfg.project;
                };
              }
            ) required.services
          ) requires
        )
      ))
    ];
    systemd.timers = lib.mapAttrs' (
      name: _:
      lib.nameValuePair "locket-token-${name}" {
        description = "locket's token of the bucket ${name}, written again before it expires";
        wantedBy = [ "timers.target" ];
        timerConfig = {
          OnActiveSec = "30min";
          OnUnitActiveSec = "30min";
          AccuracySec = "1min";
        };
      }
    ) requires;
  };
}
