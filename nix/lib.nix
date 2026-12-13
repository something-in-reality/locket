# lib.outputs: a locket's directory as its flake's outputs, each host's system, each Linux
# platform's image, and `locket`, all the command reads.
#
# The directory holds `locket.nix`, or a chain's `chain/<name>.nix`, each evaluated with
# nix/options; `modules/<module>/<part>/default.nix`, `{ nixos?; darwin?; }`, with `secrets/` and
# `home/`; and `users/<user>/`, likewise. A host's system is named by the host, or in a chain by
# `<locket>/<host>` where two lockets have a host of that name. An app is the flake input of its
# name.
{ self, platforms }:
inputs:
let
  inherit (self.inputs.nixpkgs) lib;

  directory = "${inputs.self}";

  # The locket's file at `file` evaluated with locket's options and `modules`; an error names the
  # file.
  evaluate =
    file: modules:
    (lib.evalModules {
      specialArgs = { inherit platforms; };
      modules = [
        ./options
        (lib.setDefaultModuleLocation file (import "${directory}/${file}"))
      ]
      ++ modules;
    }).config;

  # `value` without the options not set.
  set =
    value:
    if lib.isAttrs value then
      lib.mapAttrs (_: set) (lib.filterAttrs (_: option: option != null) value)
    else if lib.isList value then
      map set value
    else
      value;

  # Each locket of the directory by name, `{ file; config; }`: `locket.nix`'s by its `name`, and
  # each `chain/<name>.nix`'s by its file name, which its `name` may only repeat.
  lockets =
    let
      single = builtins.pathExists "${directory}/locket.nix";
      chained = builtins.pathExists "${directory}/chain";
      chain = lib.filterAttrs (name: type: type == "regular" && lib.hasSuffix ".nix" name) (
        builtins.readDir "${directory}/chain"
      );
    in
    if single && chained then
      throw "the locket's directory has both `locket.nix` and `chain/`: expected one"
    else if single then
      let
        config = set (evaluate "locket.nix" [ ]);
      in
      {
        ${config.name} = {
          file = "locket.nix";
          inherit config;
        };
      }
    else if chained then
      lib.mapAttrs' (
        name: _:
        let
          locket = lib.removeSuffix ".nix" name;
          file = "chain/${name}";
        in
        lib.nameValuePair locket {
          inherit file;
          config = set (
            evaluate file [ (lib.setDefaultModuleLocation "the file name of ${file}" { name = locket; }) ]
          );
        }
      ) chain
    else
      throw "the locket's directory has neither `locket.nix` nor `chain/`: expected one";

  hostsOf = locket: lockets.${locket}.config.hosts;

  # The lockets that have each host's name, by the name.
  having = lib.zipAttrs (
    lib.mapAttrsToList (locket: _: lib.mapAttrs (_: _: locket) (hostsOf locket)) lockets
  );

  named = locket: host: if lib.length having.${host} > 1 then "${locket}/${host}" else host;

  classOf = platform: if lib.hasSuffix "-darwin" platform then "darwin" else "nixos";

  # The Mac whose hypervisor runs `host` as a guest, or null.
  guestOf = host: host.machine.hypervisor.host or null;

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

  # The system of the host `name`, configured as `host` by the locket `locket`, read as `of`, whose
  # systems are `composed`, by host: locket's module of its class, with its name, roles, users,
  # locket and relay; on a Mac with a guest, the hypervisor on the kernel's PATH; on a guest, the
  # hypervisor's guest module; on an edge, the firewall admitting HTTP, HTTPS and every host's
  # `locket.serve` public ports; each part of its `modules` and of its users, refused by the module
  # system where of another class; and, with users, hjem placing their parts' and their own
  # `home/`.
  system =
    locket: of: composed: name: host:
    let
      class = classOf host.platform;
      taken = lib.concatMap parts host.modules;
      # The public ports of every host's served hostnames, which an edge serves.
      forwarded = lib.concatMap (
        other:
        lib.concatMap (served: map lib.toInt (lib.attrNames served.tcp)) (
          lib.attrValues other.config.locket.serve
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
              relay = of.config.relay or null;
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
            (class == "darwin" && lib.any (other: guestOf other == name) (lib.attrValues (hostsOf locket)))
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
        ++ lib.optional (class == "nixos" && guestOf host != null) self.inputs.hypervisor.nixosModules.guest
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

  # The host `host` of the locket `locket` as the command reads it: its configuration's name, its
  # system's store path and derivation, its platform, the records of `locket.hostnames`, the
  # forwards of `locket.serve`, each sealed file it reads with its owner, `locket.buckets`, and the
  # ports its own firewall admits.
  evaluated =
    locket: host:
    let
      inherit (systems.${locket}.${host}) config;
      toplevel = config.system.build.toplevel;
      firewall = config.networking.firewall or { };
      ports = configured: lib.sort lib.lessThan (lib.unique configured);
    in
    {
      configuration = named locket host;
      system = {
        path = toplevel.outPath;
        derivation = toplevel.drvPath;
      };
      platform = config.nixpkgs.hostPlatform.system;
      hostnames = lib.mapAttrs (_: hostname: {
        records = map (record: { inherit (record) type value; }) hostname.records;
      }) config.locket.hostnames;
      serve = lib.mapAttrs (
        _: served:
        lib.mapAttrs (_: forward: {
          inherit (forward) port tls proxy;
        }) served.tcp
      ) config.locket.serve;
      secrets = lib.mapAttrs (_: secret: secret.owner) config.locket.secrets;
      buckets = lib.mapAttrs (_: bucket: {
        inherit (bucket) vendor account directory;
      }) config.locket.buckets;
      firewall = {
        tcp = ports (firewall.allowedTCPPorts or [ ]);
        udp = ports (firewall.allowedUDPPorts or [ ]);
      };
    };

  # The app `name` of the locket `locket` as the command reads it: its input's source in the
  # store, and its package `default`'s store path and derivation on each platform of a builder.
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
  # Each locket's file as evaluated, each host as evaluated, and each app's input, by locket.
  locket = {
    lockets = lib.mapAttrs (_: of: of.config) lockets;
    hosts = lib.mapAttrs (
      locket: _: lib.mapAttrs (host: _: evaluated locket host) (hostsOf locket)
    ) lockets;
    apps = lib.mapAttrs (locket: of: lib.mapAttrs (app locket) of.config.apps) lockets;
  };
}
