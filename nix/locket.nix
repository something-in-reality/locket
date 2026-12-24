# One locket of a directory: its file `file`, evaluated with nix/options, each host's system, and all that
# the command reads of them. An app is the flake input of its name.
{
  self,
  platforms,
  inputs,
  directory,
}:
file:
let
  inherit (self.inputs.nixpkgs) lib;

  inherit (import ./module.nix { inherit lib directory; }) found modules sealed;

  # `value` without the options not set.
  set =
    value:
    if lib.isAttrs value then
      lib.mapAttrs (_: set) (lib.filterAttrs (_: option: option != null) value)
    else if lib.isList value then
      map set value
    else
      value;

  # The file as its options evaluate it. A file of `chain/` has the name of its locket.
  evaluated = lib.evalModules {
    specialArgs = { inherit platforms; };
    modules =
      map (lib.setDefaultModuleLocation file) (
        [ (import "${directory}/${file}") ]
        ++ lib.optional (lib.hasPrefix "chain/" file) {
          name = lib.removeSuffix ".nix" (baseNameOf file);
        }
      )
      ++ [ ./options ];
  };

  # The host `name` with its platform and its machine, of which one option says both.
  host =
    name: configured:
    let
      about = [
        "modules"
        "users"
      ];
      said = lib.filterAttrs (option: value: !lib.elem option about && value != null) configured;
      options = map (option: "`${option}`") (lib.attrNames (removeAttrs configured about));
      kind = lib.head (lib.attrNames said);
    in
    if lib.length (lib.attrNames said) != 1 then
      throw "`hosts.${name}` in `${file}` has ${
        if said == { } then
          "none"
        else
          lib.concatStringsSep " and " (map (it: "`${it}`") (lib.attrNames said))
      } of ${lib.concatStringsSep ", " options}: exactly one says what its machine is"
    else
      {
        inherit (configured) modules users;
      }
      // (
        if kind == "platform" then
          said
        else
          {
            inherit (said.${kind}.made) platform;
            machine = {
              provider = kind;
              inherit (said.${kind}.made) place settings;
            };
          }
      );

  locket = set (evaluated.config // { hosts = lib.mapAttrs host evaluated.config.hosts; });

  inherit (locket) hosts;

  classOf = platform: if lib.hasSuffix "-darwin" platform then "darwin" else "nixos";

  # The modules that the host `name` lists and those of each of its users, each with the users in whose homes
  # it places files.
  taken =
    name:
    let
      inherit (hosts.${name}) users;
      listed =
        entry:
        let
          at = found "modules/${entry}";
        in
        lib.throwIf (
          at == [ ]
        ) "`hosts.${name}.modules` in `${file}` lists `${entry}`: no module at `modules/${entry}`" at;
      placed =
        users:
        map (module: {
          inherit module users;
        });
    in
    placed users (lib.unique (lib.concatMap listed hosts.${name}.modules))
    ++ lib.concatMap (user: placed [ user ] (found "users/${user}")) users;

  # The system of the host `name`, configured as `host`: on NixOS the profile `host`, on a Mac the
  # kernel's module, with the kernel enabled, and its name, users, locket and relay; on a Mac, the
  # app Hypervisor, whose program the component `hypervisor` runs, where the Mac has a primary user,
  # whose guests they are; on a guest of a Mac, the app's guest module; on the proxy, where it runs
  # NixOS, the relay, and the firewall admitting HTTP, HTTPS and every host's `locket.serve` public
  # ports; hjem, where the host has users; and each module that it lists, and of its users.
  system =
    name: host:
    let
      class = classOf host.platform;
      # The public ports of every host's served hostnames, which the proxy serves.
      forwarded = lib.concatMap (
        other:
        lib.concatMap (served: map lib.toInt (lib.attrNames served.tcp)) (
          lib.attrValues other.config.locket.serve
        )
      ) (lib.attrValues systems);
    in
    {
      nixos = self.inputs.nixpkgs.lib.nixosSystem;
      darwin = self.inputs.nix-darwin.lib.darwinSystem;
    }
    .${class}
      {
        specialArgs = { inherit inputs; };
        modules = [
          {
            nixos = self.nixosModules.host;
            darwin = self.darwinModules.locket;
          }
          .${class}
          (lib.setDefaultModuleLocation file {
            nixpkgs.hostPlatform = host.platform;
            networking.hostName = name;
            services.locket.enable = true;
            locket = {
              inherit (locket) name;
              inherit (host) users;
              relay = locket.relay or null;
            };
            users.users = lib.genAttrs host.users (
              user:
              {
                nixos.isNormalUser = lib.mkDefault true;
                darwin.home = lib.mkDefault "/Users/${user}";
              }
              .${class}
            );
          })
        ]
        ++ lib.optionals (class == "darwin") [
          self.inputs.hypervisor.darwinModules.default
          (lib.setDefaultModuleLocation file (
            { config, ... }:
            {
              services.hypervisor.enable = lib.mkDefault (config.system.primaryUser != null);
              launchd.daemons.locket.path = lib.mkIf config.services.hypervisor.enable [
                (dirOf config.services.hypervisor.command)
              ];
            }
          ))
        ]
        ++ lib.optionals (class == "nixos" && host.machine.provider or null == "hypervisor") [
          self.inputs.hypervisor.nixosModules.guest
        ]
        ++ lib.optional (class == "nixos" && name == locket.proxy or null) (
          lib.setDefaultModuleLocation file {
            networking.firewall.allowedTCPPorts = [
              80
              443
            ]
            ++ forwarded;
            locket.relaying = true;
          }
        )
        ++ lib.optionals (host.users != [ ]) [
          self.inputs.hjem."${class}Modules".default
          { hjem.clobberByDefault = true; }
        ]
        ++ lib.concatMap ({ module, users }: modules class users module) (taken name);
      };

  systems = lib.mapAttrs system hosts;

  # The host whose system is `system` as the command reads it: its system's store path and derivation, what
  # a NixOS system boots, its platform, the records of `locket.records`, the forwards of `locket.serve`, each sealed file by the path
  # below /run/secrets where it is opened, `locket.buckets`, and the ports its own firewall admits.
  hostOf =
    system:
    let
      inherit (system) config;
      toplevel = config.system.build.toplevel;
      firewall = config.networking.firewall or { };
      ports = configured: lib.sort lib.lessThan (lib.unique configured);
      record =
        type:
        map (value: {
          inherit type value;
        });
    in
    {
      system = {
        path = toplevel.outPath;
        derivation = toplevel.drvPath;
      };
      boots =
        if config.nixpkgs.hostPlatform.isLinux then import ./boots.nix { inherit config lib; } else null;
      platform = config.nixpkgs.hostPlatform.system;
      records = lib.mapAttrs (
        _: records: lib.concatLists (lib.mapAttrsToList record records)
      ) config.locket.records;
      serve = lib.mapAttrs (
        _: served:
        lib.mapAttrs (_: forward: {
          inherit (forward) port tls proxy;
        }) served.tcp
      ) config.locket.serve;
      secrets = config.locket.sealed;
      buckets = lib.mapAttrs (_: bucket: {
        inherit (bucket) vendor account;
      }) config.locket.buckets;
      firewall = {
        tcp = ports (firewall.allowedTCPPorts or [ ]);
        udp = ports (firewall.allowedUDPPorts or [ ]);
      };
    };

  # The app `name` as the command reads it: its input's source as a store path of its own, which that
  # of an input `path:./<name>`, a directory within the locket's, is not yet; and its package
  # `default`'s store path and derivation on the platform of the builder, which builds it.
  app =
    name: _:
    let
      input = inputs.${name} or (throw "no flake input `${name}` for the app `${name}`");
      builder = locket.builder or (throw "the locket has no `builder` for the app `${name}`");
      inherit (hosts.${builder} or (throw "the locket has no host `${builder}`, its `builder`")) platform;
      package = input.packages.${platform}.default;
    in
    {
      source = builtins.path {
        path = input.outPath;
        name = "source";
      };
      package = {
        path = package.outPath;
        derivation = package.drvPath;
      };
      inherit platform;
    };

  # The file of each provider's token, in the folder that `accounts.<provider>` names.
  tokens = lib.mapAttrs (
    provider: _:
    let
      folder = lib.last evaluated.options.accounts.${provider}.definitions;
      relative = lib.removePrefix "${directory}/" (toString folder);
    in
    "${builtins.unsafeDiscardStringContext relative}/token.secret"
  ) locket.accounts;
in
{
  inherit file systems;
  inherit (locket) name accounts;

  # The sealed files that the locket reads.
  sealed =
    lib.attrValues tokens
    ++ lib.concatMap (name: lib.concatMap ({ module, users }: sealed users module) (taken name)) (
      lib.attrNames hosts
    );

  # The systems of the hosts of `class`.
  configurations = class: lib.filterAttrs (name: _: classOf hosts.${name}.platform == class) systems;

  # The format of the declarations that this release of locket makes, the locket as its file configures
  # it, with the resources that each account means, each host as evaluated, each app's input, and the published
  # image of each platform, from which a machine is made.
  printed = {
    inherit (self.packages.${lib.head platforms}.default) format;
    locket = removeAttrs locket [ "users" ] // {
      hosts = lib.mapAttrs (_: host: removeAttrs host [ "modules" ]) hosts;
      accounts = lib.mapAttrs (_: lib.mapAttrs (_: account: account.resources)) locket.accounts;
    };
    inherit tokens;
    hosts = lib.mapAttrs (_: hostOf) systems;
    apps = lib.mapAttrs app locket.apps;
    images = lib.importJSON ./images.json;
  };
}
