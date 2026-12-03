# lib.compose: a host's system from its configuration, which build renders as TOML, infrastructure's tree,
# the locket's locked flake inputs, and the locket's systems by host name, through nixpkgs'
# `lib.nixosSystem` or nix-darwin's `lib.darwinSystem` by the configuration's class. A darwin host
# reads of its guests' systems the devices each states; a guest's system reads nothing of its
# hypervisor's, so the systems refer to each other without a cycle.
{ self }:
configured: infrastructure: inputs: systems:
let
  inherit (inputs.nixpkgs) lib;
  inherit (configured) class;

  # The configuration with each guest of a darwin host given the devices its own system states,
  # `locket.<device>` of each of devices.nix's.
  devices = lib.attrNames (import ./devices.nix lib);
  host =
    configured
    // lib.optionalAttrs (configured ? guests) {
      guests = map (
        guest: guest // lib.getAttrs devices systems.${guest.name}.config.locket
      ) configured.guests;
    };

  # One part of infrastructure, a `.nix` file or a directory, or one managed file, alone in the
  # store, so the system changes only with the files its configuration names; less a part's
  # `home/` tree, whose files are managed files with store copies of their own, and its
  # `secrets/`, which reach the system rekeyed through its process. The name is constant, since a
  # store name refuses the leading period a managed file's name may carry.
  source =
    path:
    let
      root = "${infrastructure}/${path}";
    in
    builtins.path {
      path = root;
      name = "source";
      filter =
        below: type:
        !(
          type == "directory"
          && lib.elem below [
            "${root}/${host.files-directory}"
            "${root}/secrets"
          ]
        );
    };

  # The part at `path` of the declaration, one of the configuration's `modules`, which
  # `declaration` lists: each part of the modules a host takes, and each user's folder, one part.
  # A part is `{ inputs?; nixos?; darwin?; }`: the module for NixOS hosts, the module for darwin
  # hosts, and its `inputs`, which locket writes into the locket's flake and each module receives
  # as `inputs`. The host's class imports its own; any other key is refused by name.
  module =
    path:
    let
      file = import (source path);
      others = lib.subtractLists [ "nixos" "darwin" "inputs" ] (lib.attrNames file);
    in
    if others != [ ] then
      throw "unknown attributes in `${path}`: ${lib.concatStringsSep ", " others}; expected `inputs`, `nixos` and `darwin`"
    else
      lib.setDefaultModuleLocation path (file.${class} or { });

  # The users that read the secrets locket.secrets names: on NixOS each of the host's users, on a
  # Mac its primary user, as whom its process opens them.
  readers = config: if class == "nixos" then config.locket.users else [ config.system.primaryUser ];

  # The secrets the host's services read, by name: on NixOS each name of
  # systemd.services.<unit>.secrets with its kind, `sealed`, `derived` or `ed25519`, and the unit
  # that states it first. A name read as two kinds, or named like a user whose secrets are at
  # `/run/locket/<user>`, fails evaluation, naming both.
  services =
    config:
    let
      stated = lib.optionals (class == "nixos") (
        lib.concatLists (
          lib.mapAttrsToList (
            unit: service: lib.mapAttrsToList (name: kind: { inherit unit name kind; }) service.secrets
          ) config.systemd.services
        )
      );
      at = secret: "`systemd.services.${secret.unit}.secrets.${secret.name}`";
    in
    lib.mapAttrs (
      name: secrets:
      let
        first = lib.head secrets;
        other = lib.findFirst (secret: secret.kind != first.kind) null secrets;
      in
      if other != null then
        throw "conflicting kinds of secret `${name}`: `${first.kind}` at ${at first} and `${other.kind}` at ${at other}"
      else if lib.elem name config.locket.users then
        throw "secret `${name}` at ${at first} is named like user `${name}`, whose secrets are at `/run/locket/${name}`"
      else
        first
    ) (lib.groupBy (secret: secret.name) stated);

  # `host`'s process, holding of the secrets the host may read those it reads alone, so its system
  # holds no other: each secret of its services by name, a sealed one as `{ sealed = <secret>; }`,
  # which a listed module's own file must hold, a derived one or a signing key as its kind, which
  # none may hold; and for each reader the secrets locket.secrets names that the reader has.
  process =
    config:
    let
      inherit (host) readable;
      at = secret: "`systemd.services.${secret.unit}.secrets.${secret.name}`";
      opened =
        secret:
        if secret.kind == "sealed" then
          {
            sealed =
              readable.services.${secret.name}
                or (throw "secret `${secret.name}` at ${at secret} not found: no module the host lists holds `<part>/secrets/${secret.name}.secret`; seal it with `locket seal modules/<module>/<part>/secrets/${secret.name}.secret`");
          }
        else if readable.services ? ${secret.name} then
          throw "derived secret `${secret.name}` at ${at secret} has the sealed file `${
            lib.head readable.services.${secret.name}."associated-data"
          }`; read it as `sealed` or remove the file"
        else
          secret.kind;
    in
    host.process
    // {
      secrets = {
        services = lib.mapAttrs (_: opened) (services config);
        users = lib.genAttrs (readers config) (
          user: lib.intersectAttrs config.locket.secrets (readable.users.${user} or { })
        );
      };
    };

  # What the host requires of the locket, its locket.requirements: the secrets its process opens
  # and the names locket.secrets gives its users; on NixOS also what it requires of the accounts,
  # nixos/accounts.nix's options and each port networking.firewall admits, as
  # `<port>[-<port>]/<protocol>`.
  requirements =
    config:
    let
      inherit (config.networking) firewall;
      # A record of `base` as stated: of `content`, or of a TXT record's `dkim`, a signing key a
      # service of the host reads, else evaluation fails.
      signed =
        base: record:
        let
          at = "record `${record.type}` of `locket.dns.\"${base}\"`";
          kind = (services config).${record.dkim}.kind or null;
        in
        if (record.content == null) == (record.dkim == null) then
          throw "${at} states one of `content` and `dkim`"
        else if record.dkim != null && record.type != "TXT" then
          throw "${at} states `dkim`, a TXT record's content"
        else if record.dkim != null && kind != "ed25519" then
          throw "DKIM key `${record.dkim}` of ${at} is no signing key a service reads: read it as `systemd.services.<unit>.secrets.${record.dkim} = \"ed25519\"`"
        else
          record;
      # A domain's sender as stated, its key the own sealed secret of a module the host lists,
      # else evaluation fails.
      sender =
        domain: sender:
        if host.readable.services ? ${sender.key} then
          sender
        else
          throw "Resend key `${sender.key}` of `locket.resend.\"${domain}\"` not found: no module the host lists holds `<part>/secrets/${sender.key}.secret`; seal it with `locket seal modules/<module>/<part>/secrets/${sender.key}.secret`";
      ports =
        protocol: ports: ranges:
        map (port: "${toString port}/${protocol}") ports
        ++ map (range: "${toString range.from}-${toString range.to}/${protocol}") ranges;
    in
    {
      secrets = {
        opened = config.locket.process.secrets;
        named = lib.attrNames config.locket.secrets;
      };
    }
    // lib.optionalAttrs (class == "nixos") {
      accounts = {
        inherit (config.locket) names;
        resend = lib.mapAttrs sender config.locket.resend;
        dns = lib.mapAttrs (base: map (signed base)) config.locket.dns;
        ports =
          ports "tcp" firewall.allowedTCPPorts firewall.allowedTCPPortRanges
          ++ ports "udp" firewall.allowedUDPPorts firewall.allowedUDPPortRanges;
      };
    };

  # Why `path`, a locket.secrets path, is refused, or null.
  refused =
    path:
    if path == "" then
      "empty path"
    else if lib.hasPrefix "/" path then
      "absolute path; a path is relative to the home"
    else if
      lib.any (
        part:
        lib.elem part [
          ""
          "."
          ".."
        ]
      ) (lib.splitString "/" path)
    then
      "a path of plain components, without `.`, `..` or empty ones"
    else
      null;

  # The host's managed files as hjem's, under its owner, one of the host's users, at its path
  # below the owner's home: each home file linked to its store copy, and for each reader, each
  # secret of theirs locket.secrets names with a path linked to `<user>/<name>` below the link
  # `secrets`. The link names its source as stated, so a secret's link follows each swap of
  # `secrets`. One user's path has one source, whether or not the user has the secret.
  hjemFiles =
    { config, ... }:
    let
      inherit (config.locket) users files;
      opened = config.locket.process.secrets.users;
      owners = lib.subtractLists users (lib.unique (map (file: file.owner) files));
      linked = lib.filterAttrs (_: secret: secret.path != null) config.locket.secrets;
      invalid = lib.filterAttrs (_: secret: refused secret.path != null) linked;
      claimed =
        map (file: {
          inherit (file) owner path;
          from = "`${file.source}`";
          source = source file.source;
        }) files
        ++ lib.concatLists (
          lib.mapAttrsToList (
            name: secret:
            map (owner: {
              inherit owner name;
              inherit (secret) path;
              from = "`locket.secrets.${name}.path`";
              source = "${config.services.locket.secrets}/${owner}/${name}";
            }) (readers config)
          ) linked
        );
      placed = lib.filter (file: !(file ? name) || opened.${file.owner} ? ${file.name}) claimed;
      claims = lib.groupBy (file: "~${file.owner}/${file.path}") claimed;
      duplicates = lib.filterAttrs (_: claimed: lib.length claimed > 1) claims;
    in
    {
      # A managed file replaces a file already at its path: the declaration states each home's
      # managed files.
      hjem.clobberByDefault = true;
      hjem.users = lib.genAttrs users (user: {
        files = lib.listToAttrs (
          map (
            file:
            lib.nameValuePair file.path {
              inherit (file) source;
              followSymlinks = false;
            }
          ) (lib.filter (file: file.owner == user) placed)
        );
      });
      assertions = [
        {
          assertion = owners == [ ];
          message = "files declared for users ${lib.concatStringsSep ", " owners} missing from the host's `users`";
        }
      ]
      ++ lib.mapAttrsToList (path: claimed: {
        assertion = false;
        message = "duplicate source for `${path}`: ${
          lib.concatMapStringsSep " and " (file: file.from) claimed
        }";
      }) duplicates
      ++ lib.mapAttrsToList (name: secret: {
        assertion = false;
        message = "invalid `locket.secrets.${name}.path` `${secret.path}`: ${refused secret.path}";
      }) invalid;
    };

  # The configuration the system was composed from, linked from its toplevel as
  # `configuration.json`: `host` less what its process reads, with each secret its services read
  # by its kind, `sealed`, `derived` or `ed25519`, and on NixOS
  # each Resend domain it sends from with its key rekeyed for the host, by which a later `deploy`
  # removes a domain no host states; each input of the locket's flake by its short revision,
  # locket by the version of the package the host carries, and the hypervisor, which locket
  # locks, for a guest and for a host that runs one; and the store path of each module and
  # managed file `host` names, by its path in infrastructure.
  linked =
    { config, ... }:
    let
      revision = _: input: input.shortRev or input.narHash or "";
      paths = host.modules ++ map (file: file.source) host.files;
      virtual = host ? hypervisor || (host.guests or [ ]) != [ ];
      configuration = builtins.toFile "configuration.json" (
        builtins.toJSON {
          configuration =
            removeAttrs host [
              "process"
              "readable"
            ]
            // {
              secrets = lib.mapAttrs (_: secret: secret.kind) (services config);
            }
            // lib.optionalAttrs (class == "nixos") {
              resend = lib.mapAttrs (_: sender: {
                key = host.readable.services.${sender.key};
              }) config.locket.requirements.accounts.resend;
            };
          inputs =
            lib.mapAttrs revision inputs
            // {
              locket = config.services.locket.package.version;
            }
            // lib.optionalAttrs virtual {
              hypervisor = revision "hypervisor" self.inputs.hypervisor;
            };
          sources = lib.genAttrs paths (path: "${source path}");
        }
      );
    in
    {
      system.systemBuilderCommands = "ln -s ${configuration} $out/configuration.json";
    };

  # `host` with the value of each field build omits where it is absent: on the base system no name
  # and no membership; on NixOS no hypervisor; its process holding the secrets the
  # host reads; and what it requires of the locket. options.locket holds no defaults, so this
  # definition is the one definition of each of its options.
  defined =
    { config, ... }:
    {
      locket = {
        name = null;
        membership = null;
      }
      // lib.optionalAttrs (class == "nixos") {
        hypervisor = null;
      }
      // host
      // {
        process = process config;
        requirements = requirements config;
      };
    };

  classes = {
    nixos = lib.nixosSystem {
      specialArgs = { inherit inputs; };
      modules = [
        ./nixos/boot.nix
        ./nixos/filesystem.nix
        ./nixos/image.nix
        ./nixos/locket.nix
        self.inputs.hjem.nixosModules.default
        (import ./configuration.nix { inherit self; })
        defined
        hjemFiles
        linked
        ./nixos/configuration.nix
      ]
      # A guest runs what the hypervisor's machine expects of it.
      ++ lib.optionals (host ? hypervisor) [
        self.inputs.hypervisor.nixosModules.guest
        ./nixos/guest.nix
      ]
      ++ map module host.modules;
    };

    darwin = inputs.nix-darwin.lib.darwinSystem {
      specialArgs = { inherit inputs; };
      modules = [
        (import ./darwin/guests.nix { inherit self; })
        (import ./darwin/locket.nix { inherit self; })
        self.inputs.hjem.darwinModules.default
        (import ./configuration.nix { inherit self; })
        defined
        hjemFiles
        linked
        ./darwin/configuration.nix
      ]
      ++ map module host.modules;
    };
  };
in
classes.${class}
