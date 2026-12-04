# What the host's system states to the rest of the locket, system.build.configuration, linked
# from its toplevel as `configuration.json`: `units`, each unit by name with its service and grant;
# `requirements`, provider::Requirements; what it was composed from: its `modules`, `users` and
# `files`, each secret its services read by its kind, the names its users read as `user-secrets`, each input of the locket's flake by its
# short revision, and `sources`, the store path of each part and managed file by its path in the
# declaration; and what each class adds under `locket.configuration`. build::System reads it.
#
# A refusal is an assertion, in locket's words, which both the toplevel and this file evaluate, on
# either class: a unit's name or prefix out of their grammar, two units of one service, an ingress
# to a unit the host has not, an ingress no host of the locket implements, read of every host's
# `locket.ingress.controller` through `systems`, a host whose platform no host's
# `locket.builder.enable` builds for, a record publishing the key of no service's `ed25519` secret; and each module's own, the gateway's among them.
{ source }:
{
  config,
  lib,
  inputs,
  systems,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket;

  # A DNS label, as identity::Name; a prefix is labels joined by `/`.
  label = "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?";
  prefix = "${label}(/${label})*";
  matches = pattern: text: builtins.match pattern text != null;

  names = map (
    unit: "invalid unit name `${unit}`: expected a DNS label of lowercase letters, digits and `-`"
  ) (lib.filter (unit: !matches label unit) (lib.attrNames cfg.units));
  prefixes = lib.concatLists (
    lib.mapAttrsToList (
      unit: declared:
      map (
        stated:
        "invalid prefix `${stated}` of unit `${unit}`: expected names joined by `/`, each lowercase letters, digits and `-`"
      ) (lib.filter (stated: !matches prefix stated) (declared.append ++ declared.read))
    ) cfg.units
  );
  services =
    lib.mapAttrsToList
      (
        service: units:
        "duplicate unit of service `${service}`: ${
          lib.concatMapStringsSep " and " (unit: "`${unit}`") units
        }"
      )
      (
        lib.filterAttrs (_: units: lib.length units > 1) (
          lib.groupBy (unit: cfg.units.${unit}.service) (lib.attrNames cfg.units)
        )
      );
  targets = lib.mapAttrsToList (name: http: "unknown unit `${http.unit}` of ingress `${name}`") (
    lib.filterAttrs (_: http: !(cfg.units ? ${http.unit})) cfg.ingress.http
  );
  offers = cfg.ingress.http != { } || cfg.ingress.tcp != [ ];
  implemented = lib.any (system: system.config.locket.ingress.controller != null) (
    lib.attrValues systems
  );
  ingress =
    lib.optional (offers && !implemented)
      "unimplemented ingress of host `${toString cfg.name}`\nhelp: enable on one host a module that sets `locket.ingress.controller`";
  # A host of the locket, not the base system, needs a builder of its platform.
  built = lib.any (
    system: system.config.locket.builder.enable && system.config.locket.system == cfg.system
  ) (lib.attrValues systems);
  builder =
    lib.optional (cfg.name != null && !built)
      "missing builder of platform `${cfg.system}` for host `${cfg.name}`\nhelp: set `locket.builder.enable` on a host of that platform";
  # A record that publishes a public key names a signing key a service of the host reads.
  keys =
    map
      (
        record:
        "unknown signing key `${record.value.public-key}` of record `${record.type} ${record.name}`\nhelp: read it as `systemd.services.<service>.secrets.${record.value.public-key} = \"ed25519\"`"
      )
      (
        lib.filter (
          record:
          record.value ? public-key && cfg.opened.services.${record.value.public-key} or null != "ed25519"
        ) cfg.requires.records
      );
  refusals = names ++ prefixes ++ services ++ targets ++ ingress ++ builder ++ keys;
  revision = input: input.shortRev or input.narHash or "";
  paths = cfg.modules ++ map (file: file.source) cfg.files;
in
{
  options.locket.configuration = mkOption {
    type = types.attrsOf types.anything;
    internal = true;
    description = "What `configuration.json` holds, as build::System reads it.";
  };

  config = {
    locket.configuration = {
      units = lib.mapAttrs (_: unit: {
        inherit (unit)
          service
          append
          read
          serves
          ;
      }) cfg.units;
      inherit (cfg)
        requirements
        modules
        users
        files
        ;
      secrets = lib.mapAttrs (
        _: secret: if secret ? sealed then "sealed" else secret
      ) cfg.opened.services;
      inputs = lib.mapAttrs (_: revision) inputs;
      sources = lib.genAttrs paths (path: "${source path}");
    }
    // lib.optionalAttrs (cfg.secrets != { }) { user-secrets = lib.attrNames cfg.secrets; };
    assertions = map (message: {
      assertion = false;
      inherit message;
    }) refusals;
    # The file refuses as the toplevel does: by every failed assertion of the host's modules.
    system.build.configuration = builtins.toFile "configuration.json" (
      lib.asserts.checkAssertWarn config.assertions [ ] (builtins.toJSON cfg.configuration)
    );
    system.systemBuilderCommands = "ln -s ${config.system.build.configuration} $out/configuration.json";
  };
}
