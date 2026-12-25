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
  inherit (import ./options/types.nix lib) located providers;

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
    specialArgs = { inherit platforms inputs; };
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
        inherit (configured) users;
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

  # The path in the locket's directory of the sealed file at `path`, which `of` is given.
  sealedFile =
    of: path:
    let
      file = builtins.unsafeDiscardStringContext (toString path);
      root = builtins.unsafeDiscardStringContext "${directory}/";
    in
    lib.throwIfNot (lib.hasPrefix root file && lib.hasSuffix ".secret" file)
      "${of} is `${file}`: it is a sealed file of the locket's directory, `<path>.secret`"
      (lib.removePrefix root file);

  # What `storage` names: a folder, or a bucket with the one account that makes it.
  storage =
    let
      address = locket.storage;
      scheme = lib.head (lib.splitString "://" address);
      makes = lib.concatLists (
        lib.mapAttrsToList (
          provider:
          lib.mapAttrsToList (
            place: account:
            lib.optional (account.storage ? ${scheme}) ({
              inherit provider place;
              key = sealedFile "the key of a bucket" (locket.accounts.${provider}.path + "/storage.secret");
              settings = account.storage.${scheme};
            })
          )
        ) accounts
      );
      buckets = lib.concatLists makes;
    in
    {
      inherit address;
    }
    // lib.optionalAttrs (scheme != "file") {
      bucket =
        if lib.length buckets == 1 then
          lib.head buckets
        else
          throw "`storage` in `${file}` is `${address}`, and ${
            if buckets == [ ] then "no account" else "more than one account"
          } of `accounts` says where a bucket of `${scheme}` is made: exactly one does";
    };

  # The sealed key of the bucket, if the storage is one.
  keys = lib.optional (locket ? storage && storage ? bucket) storage.bucket.key;

  classOf = platform: if lib.hasSuffix "-darwin" platform then "darwin" else "nixos";

  # What the host `name` lists as `modules`: each path, and each module that is none.
  listed = name: lib.partition located evaluated.config.hosts.${name}.modules;

  # The modules at the paths that the host `name` lists and those of each of its users, each with the users in whose
  # homes it places files.
  taken =
    name:
    let
      inherit (hosts.${name}) users;
      at =
        path:
        lib.throwIfNot (builtins.pathExists path)
          "`hosts.${name}.modules` in `${file}` has `${lib.removePrefix "${directory}/" (toString path)}`, which does not exist"
          (found (toString path));
      placed =
        users:
        map (module: {
          inherit module users;
        });
      own = user: "${directory}/users/${user}";
    in
    placed users (lib.unique (lib.concatMap at (listed name).right))
    ++ lib.concatMap (
      user: placed [ user ] (lib.optionals (builtins.pathExists (own user)) (found (own user)))
    ) users;

  # What a machine of `provider` needs in its system: the provider's module `guest.nix`, if it has one, a function of
  # the inputs of locket's flake.
  guest =
    provider:
    map (module: import module self.inputs) (
      lib.attrValues (lib.filterAttrs (name: _: name == provider) (providers "guest"))
    );

  # The component `name` as `said`, the outputs of the flake of an app or of a provider, says it, and as the
  # locket's files give it, `given`. The flake says values alone, and nothing else of a host: its world, and
  # its settings, topics and memory, which are defaults that a host's modules may replace. Each is given its
  # priority here, which leaves one with a priority or a condition of its own as an attribute set that its
  # option's type refuses.
  placed =
    name: said: given:
    let
      component =
        said.component
          or (throw "the flake input `${name}` has no `component`, as `lib.app` and `lib.provider` make one");
      others = lib.attrNames (
        removeAttrs component [
          "memory"
          "settings"
          "topics"
          "world"
        ]
      );
    in
    lib.throwIf (others != [ ])
      "the flake input `${name}` has `component.${lib.head others}`: it says its `world`, `settings`, `topics` and `memory` alone"
      (
        lib.mapAttrsRecursive (_: lib.mkDefault) (removeAttrs component [ "world" ])
        // lib.mapAttrs (_: lib.mkOverride lib.modules.defaultOverridePriority) (
          given // { inherit (component) world; }
        )
      );

  # The outputs of the flake input `name`, which `what` is.
  input = what: name: inputs.${name} or (throw "no flake input `${name}` for the ${what} `${name}`");

  # What the locket's flake says of its own providers, as the flake of any other says it.
  own = lib.mapAttrs (
    provider: _:
    let
      source = ../providers + "/${provider}";
    in
    import ./accounts.nix lib source (import "${source}/provider.nix")
  ) (providers "account");

  # The components of the apps on the host `name`, each the flake input of its name, with the hostnames and
  # the secrets that the file has for it.
  apps =
    name:
    lib.mapAttrs (
      app:
      { hostnames, secrets, ... }:
      let
        said = input "app" app;
      in
      placed app said {
        inherit hostnames secrets;
        package = said.packages.${hosts.${name}.platform}.default;
      }
    ) (lib.filterAttrs (_: app: lib.elem name app.hosts) locket.apps);

  # The components of the providers that have an account, on the builder's host, each with the token of its
  # accounts.
  accounting =
    name:
    lib.mapAttrs (
      provider:
      { path, ... }:
      let
        said = own.${provider} or (input "provider" provider);
      in
      lib.throwIf (locket.apps ? ${provider})
        "`${provider}` in `${file}` is an app and a provider of `accounts`: the name is of one component"
        placed
        provider
        said
        (
          {
            secrets.token = path + "/token.secret";
            inherit (said.provider) zones;
          }
          // lib.optionalAttrs (!own ? ${provider}) {
            package = said.packages.${hosts.${name}.platform}.default;
          }
        )
    ) (lib.optionalAttrs (name == locket.builder or null) used);

  # The system of the host `name`, configured as `host`: on NixOS the profile `host`, on a Mac the
  # kernel's module, with the kernel enabled, and its name, users, apps, locket and relay; what its machine needs; on
  # a Mac, whether hosts of the locket are its guests; on the
  # proxy, where it runs NixOS, the relay, and the firewall admitting HTTP, HTTPS and every host's `locket.serve`
  # public ports; hjem, where the host has users; and each module that it lists, and of its users.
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
              components = lib.mkMerge [
                (apps name)
                (accounting name)
              ];
              inherit (locket) name;
              inherit (host) users;
              builder.enable = name == locket.builder or null;
              relay = locket.relay or null;
              sealed = lib.genAttrs' keys (lib.nameValuePair "storage/key.json");
              # A folder is the database's host's alone.
              storage =
                if lib.hasPrefix "file://" (locket.storage or "") && name != locket.database then
                  null
                else
                  locket.storage or null;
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
        ++ guest (host.machine.provider or null)
        ++ lib.optional (class == "darwin") (
          lib.setDefaultModuleLocation file {
            locket.hypervisor.enable = lib.any (
              {
                machine ? null,
                ...
              }:
              machine.provider or null == "hypervisor" && machine.place == name
            ) (lib.attrValues hosts);
          }
        )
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
          {
            hjem = {
              clobberByDefault = true;
              users = lib.genAttrs host.users (_: { });
            };
          }
        ]
        ++ (listed name).wrong
        ++ lib.concatMap ({ module, users }: modules class users module) (taken name);
      };

  systems = lib.mapAttrs system hosts;

  # The host whose system is `system` as the command reads it: its system's store path and derivation, what a
  # NixOS system boots, its platform, the records of `locket.records`, the forwards of `locket.serve`, the
  # sealed files of each component by its names for them, which are for the component that switches the host
  # the paths below /run/secrets where it opens them, the ports its own firewall admits, and what its modules
  # warn of.
  hostOf =
    system:
    let
      inherit (system) config;
      toplevel = config.system.build.toplevel;
      firewall = config.networking.firewall or { };
      switcher = if config.nixpkgs.hostPlatform.isDarwin then "nix-darwin" else "nixos";
      own = lib.mapAttrs (
        name: component:
        lib.mapAttrs (
          secret: sealedFile "the secret `${secret}` of the component `${name}`"
        ) component.secrets
      ) config.locket.components;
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
      components = lib.mapAttrs (_: component: component.file.outPath) config.locket.components;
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
      secrets = lib.filterAttrs (_: files: files != { }) (
        own // { ${switcher} = own.${switcher} // config.locket.sealed; }
      );
      firewall = {
        tcp = ports (firewall.allowedTCPPorts or [ ]);
        udp = ports (firewall.allowedUDPPorts or [ ]);
      };
      inherit (config) warnings;
    };

  # What every host knows of the component `name`: the hosts in whose systems it is, and what they configure of it.
  component =
    name:
    let
      on = lib.filterAttrs (_: system: system.config.locket.components ? ${name}) systems;
      said = lib.unique (
        lib.mapAttrsToList (
          _: system:
          let
            component = system.config.locket.components.${name};
          in
          {
            inherit (component)
              hostnames
              topics
              world
              zones
              ;
          }
        ) on
      );
    in
    lib.throwIf (lib.length said > 1)
      "`locket.components.${name}` differs from one host to another: `${lib.concatStringsSep "`, `" (lib.attrNames on)}`"
      (
        lib.head said
        // {
          hosts = lib.attrNames on;
          # Whether it is of the flake input of its name.
          input = locket.apps ? ${name} || (used ? ${name} && !own ? ${name});
        }
      );

  components =
    let
      unknown = lib.concatMap (app: lib.subtractLists (lib.attrNames hosts) app.hosts) (
        lib.attrValues locket.apps
      );
    in
    lib.throwIf (unknown != [ ]) "an app in `${file}` is on the unknown host `${lib.head unknown}`" (
      lib.genAttrs (lib.unique (
        lib.concatMap (system: lib.attrNames system.config.locket.components) (lib.attrValues systems)
      )) component
    );

  # The accounts of each provider, and the providers that have any.
  accounts = lib.mapAttrs (_: folder: folder.accounts) locket.accounts;
  used = lib.filterAttrs (_: folder: folder.accounts != { }) locket.accounts;
in
{
  inherit file systems;
  inherit (locket) name;
  inherit accounts;

  # The sealed files that the locket reads.
  sealed =
    lib.mapAttrsToList (
      provider: { path, ... }: sealedFile "the token of `${provider}`" (path + "/token.secret")
    ) used
    ++ keys
    ++ lib.concatLists (
      lib.mapAttrsToList (
        app: { secrets, ... }: map (sealedFile "a secret of the app `${app}`") (lib.attrValues secrets)
      ) locket.apps
    )
    ++ lib.concatMap (name: lib.concatMap ({ module, users }: sealed users module) (taken name)) (
      lib.attrNames hosts
    );

  # The systems of the hosts of `class`.
  configurations = class: lib.filterAttrs (name: _: classOf hosts.${name}.platform == class) systems;

  # The format of the declarations that this release of locket makes, the locket as its file configures
  # it, with the resources that each account means and what makes its storage, each host and component as evaluated, and
  # the published image of each platform, from which a machine is made.
  printed = {
    inherit (self.packages.${lib.head platforms}.default) format;
    locket =
      removeAttrs locket [
        "apps"
        "users"
      ]
      // {
        inherit hosts;
        accounts = lib.mapAttrs (_: lib.mapAttrs (_: account: account.resources)) accounts;
      }
      // lib.optionalAttrs (locket ? storage) { inherit storage; };
    hosts = lib.mapAttrs (_: hostOf) systems;
    inherit components;
    images = lib.importJSON ./images.json;
  };
}
