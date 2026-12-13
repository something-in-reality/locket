# lib.outputs: the outputs of a locket's flake, whose `flake.nix` is
#
#   {
#     inputs.locket.url = "github:something-in-reality/locket";
#     outputs = inputs: inputs.locket.lib.outputs inputs;
#   }
#
# with each input its modules take. The flake's directory is the locket's: `locket.toml`, or a
# chain's `chain/<name>.toml`; `modules/<module>/<part>/`, a part being a directory of its module
# holding `default.nix`; `users/<user>/`. The outputs are nix's standard ones,
# `nixosConfigurations` and `darwinConfigurations`: each host's system, by the host's name, or in
# a chain by `<locket>/<host>` where another locket of the chain states a host of that name;
# `packages.<system>.image`, the base image of each Linux platform (image.nix), of the nixpkgs
# the hosts' systems are of; and `locket`, what the `locket` command evaluates of the directory,
# once.
#
# A host's system is nixpkgs' `nixosSystem` or nix-darwin's `darwinSystem`, by its platform's
# class, of: locket's module of the class; its name, platform, roles and users as the file states
# them, its locket's name and relay, and each of its users as an account of its class; on a Mac
# that a host of its locket is a guest of, the hypervisor's `darwinModules.default` with
# `services.hypervisor` enabled for the primary user and its `command` on the kernel's PATH, as
# `hypervisor`, the program the `hypervisor` component runs; on a guest of a
# Mac, the hypervisor's `nixosModules.guest`; on an edge, the firewall
# admitting HTTP, HTTPS and each port of every host's `locket.hostnames`; the module
# of the class of each part its `modules` names, and of each of its users' `users/<user>`, each
# given its attribute's name as its `_class`, so the module system refuses a module of another
# class; and, where it has a user, hjem, which places each file of those parts' `home/` in the
# home of each of its users, and of a user's `home/` in that user's, replacing a file already at
# its path. Every module takes `inputs`, the flake's inputs.
#
# An app is the flake input of the same name, locked by `flake.lock`; a stated app with no such
# input fails evaluation.
#
# `locket` is `{ lockets; hosts; apps; }`: each locket's file as nix reads it, `{ file; stated; }`, by
# the locket's name, each host's `machine` as machine.nix evaluates it; and each host of each locket as it evaluates, by the locket's name and then
# the host's: its configuration's name, its system's store path and derivation, its platform,
# `locket.hostnames`, each sealed file it reads by name with its owner, its `locket.buckets`, and the ports its own
# firewall admits; and each app of each locket, by the locket's name and then the app's: its
# input's source in the store, and the store path and derivation of the input's package `default`
# on each platform of a builder of its locket. The command reads every rule of the files from
# `stated`.
{ self, platforms }:
inputs:
let
  inherit (self.inputs.nixpkgs) lib;

  directory = "${inputs.self}";

  read = relative: builtins.fromTOML (builtins.readFile "${directory}/${relative}");

  machine = import ./machine.nix { inherit lib; };

  # The lockets of the directory, by name: `locket.toml`'s by its `[locket] name`, each
  # `chain/<name>.toml` by its stem.
  lockets =
    let
      of =
        file:
        let
          stated = read file;
        in
        {
          inherit file;
          stated =
            stated
            // lib.optionalAttrs (stated ? hosts) {
              hosts = lib.mapAttrs (
                host: value:
                value // lib.optionalAttrs (value ? machine) { machine = machine file host value.machine; }
              ) stated.hosts;
            };
        };
      chain = lib.filterAttrs (name: type: type == "regular" && lib.hasSuffix ".toml" name) (
        builtins.readDir "${directory}/chain"
      );
    in
    if builtins.pathExists "${directory}/locket.toml" && builtins.pathExists "${directory}/chain" then
      throw "the locket's directory holds `locket.toml` and `chain/`: expected one"
    else if builtins.pathExists "${directory}/locket.toml" then
      { ${(read "locket.toml").locket.name} = of "locket.toml"; }
    else
      lib.mapAttrs' (
        name: _: lib.nameValuePair (lib.removeSuffix ".toml" name) (of "chain/${name}")
      ) chain;

  hostsOf = locket: lockets.${locket}.stated.hosts or { };

  # The lockets that state each host's name, by the name.
  stating = lib.zipAttrs (
    lib.mapAttrsToList (locket: _: lib.mapAttrs (_: _: locket) (hostsOf locket)) lockets
  );

  named = locket: host: if lib.length stating.${host} > 1 then "${locket}/${host}" else host;

  classOf = platform: if lib.hasSuffix "-darwin" platform then "darwin" else "nixos";

  # The parts the entry `entry` of a host's `modules` names, by their paths in the directory: the
  # part `<module>/<part>`, or each directory of the module `<module>`.
  parts =
    entry:
    if lib.hasInfix "/" entry then
      [ "modules/${entry}" ]
    else
      map (name: "modules/${entry}/${name}") (
        lib.attrNames (
          lib.filterAttrs (_: type: type == "directory") (builtins.readDir "${directory}/modules/${entry}")
        )
      );

  # The modules of the part `relative` for a system of `class`: its attribute `class`, and each
  # attribute that names no class, each with its attribute's name as `_class`. The part is copied
  # to the store less its `home/` and `secrets/`, so a system changes only with what it takes.
  part =
    class: relative:
    let
      path = "${directory}/${relative}";
      excluded = map (below: "${path}/${below}") [
        "home"
        "secrets"
      ];
      source = builtins.path {
        inherit path;
        name = "source";
        filter = below: type: !(type == "directory" && lib.elem below excluded);
      };
      taken = lib.filterAttrs (
        name: _:
        name == class
        || !lib.elem name [
          "nixos"
          "darwin"
        ]
      ) (import source);
    in
    lib.mapAttrsToList (
      name: module:
      lib.setDefaultModuleLocation relative {
        _class = name;
        imports = [ module ];
      }
    ) taken;

  # The modules placing each file below the `home/` of `relative` in the home of each of `users`:
  # none where there is no user.
  home =
    relative: users:
    let
      root = "${directory}/${relative}/home";
      placed =
        file:
        let
          path = builtins.unsafeDiscardStringContext (lib.removePrefix "${root}/" (toString file));
          source = builtins.path {
            path = file;
            name = "source";
          };
        in
        lib.setDefaultModuleLocation "${relative}/home/${path}" {
          hjem.users = lib.genAttrs users (_: {
            files.${path}.source = source;
          });
        };
    in
    lib.optionals (users != [ ] && builtins.pathExists root) (
      map placed (lib.filesystem.listFilesRecursive root)
    );

  # The system of the host `name`, stated as `host` by the locket `locket`, read as `of`, whose
  # systems are `composed`, by host.
  system =
    locket: of: composed: name: host:
    let
      class = classOf host.platform;
      taken = lib.concatMap parts host.modules;
      # The ports of every host's hostnames, which an edge serves.
      forwarded = lib.concatMap (
        other:
        lib.concatMap (hostname: map lib.toInt (lib.attrNames hostname.ports)) (
          lib.attrValues other.config.locket.hostnames
        )
      ) (lib.attrValues composed);
    in
    {
      nixos = self.inputs.nixpkgs.lib.nixosSystem;
      darwin = self.inputs.nix-darwin.lib.darwinSystem;
    }
    .${class}
      {
        specialArgs = { inherit inputs; };
        modules = [
          self."${class}Modules".default
          (lib.setDefaultModuleLocation of.file {
            nixpkgs.hostPlatform = host.platform;
            networking.hostName = name;
            locket = {
              inherit (host) roles users;
              name = locket;
              relay = of.stated.locket.relay or null;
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
        ++
          lib.optionals
            (
              class == "darwin"
              && lib.any (other: (other.machine.host or null) == name) (lib.attrValues (hostsOf locket))
            )
            [
              self.inputs.hypervisor.darwinModules.default
              (
                { config, ... }:
                {
                  services.hypervisor.enable = true;
                  launchd.daemons.locket.path = [ (dirOf config.services.hypervisor.command) ];
                }
              )
            ]
        ++ lib.optional (
          class == "nixos" && (host.machine.host or null) != null
        ) self.inputs.hypervisor.nixosModules.guest
        ++ lib.optional (class == "nixos" && lib.elem "edge" host.roles) (
          lib.setDefaultModuleLocation of.file {
            networking.firewall.allowedTCPPorts = [
              80
              443
            ]
            ++ forwarded;
          }
        )
        ++ lib.concatMap (part class) (taken ++ map (user: "users/${user}") host.users)
        ++ lib.optionals (host.users != [ ]) [
          self.inputs.hjem."${class}Modules".default
          { hjem.clobberByDefault = true; }
        ]
        ++ lib.concatMap (relative: home relative host.users) taken
        ++ lib.concatMap (user: home "users/${user}" [ user ]) host.users;
      };

  systems = lib.mapAttrs (
    locket: of:
    let
      composed = lib.mapAttrs (system locket of composed) (hostsOf locket);
    in
    composed
  ) lockets;

  configurations =
    class:
    lib.listToAttrs (
      lib.concatLists (
        lib.mapAttrsToList (
          locket: _:
          lib.mapAttrsToList (host: _: lib.nameValuePair (named locket host) systems.${locket}.${host}) (
            lib.filterAttrs (_: host: classOf host.platform == class) (hostsOf locket)
          )
        ) lockets
      )
    );

  # The host `host` of the locket `locket` as the command reads it.
  evaluated =
    locket: host:
    let
      inherit (systems.${locket}.${host}) config;
      toplevel = config.system.build.toplevel;
      firewall = config.networking.firewall or { };
      ports = stated: lib.sort lib.lessThan (lib.unique stated);
    in
    {
      configuration = named locket host;
      system = {
        path = toplevel.outPath;
        derivation = toplevel.drvPath;
      };
      platform = config.nixpkgs.hostPlatform.system;
      hostnames = lib.mapAttrs (_: hostname: {
        inherit (hostname) ports;
        records = map (record: { inherit (record) type value; }) hostname.records;
      }) config.locket.hostnames;
      secrets = lib.mapAttrs (_: secret: secret.owner) config.locket.secrets;
      buckets = lib.mapAttrs (_: bucket: {
        inherit (bucket) vendor account directory;
      }) config.locket.buckets;
      firewall = {
        tcp = ports (firewall.allowedTCPPorts or [ ]);
        udp = ports (firewall.allowedUDPPorts or [ ]);
      };
    };

  # The app `name` of the locket `locket` as the command reads it.
  app =
    locket: name: _:
    let
      input = inputs.${name} or (throw "no flake input `${name}` for the app `${name}`");
      builders = lib.unique (
        map (host: host.platform) (
          lib.filter (host: lib.elem "builder" host.roles) (lib.attrValues (hostsOf locket))
        )
      );
    in
    {
      source = input.outPath;
      packages = lib.genAttrs builders (
        platform:
        let
          package = input.packages.${platform}.default;
        in
        {
          path = package.outPath;
          derivation = package.drvPath;
        }
      );
    };
in
{
  nixosConfigurations = configurations "nixos";
  darwinConfigurations = configurations "darwin";
  packages = lib.genAttrs (lib.filter (lib.hasSuffix "-linux") platforms) (system: {
    image = import ./image.nix { inherit self; } system;
  });
  locket = {
    inherit lockets;
    hosts = lib.mapAttrs (
      locket: _: lib.mapAttrs (host: _: evaluated locket host) (hostsOf locket)
    ) lockets;
    apps = lib.mapAttrs (locket: of: lib.mapAttrs (app locket) (of.stated.apps or { })) lockets;
  };
}
