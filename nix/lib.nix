# lib.outputs: a locket's directory as its flake's outputs, each host's system, each Linux
# platform's image, and `locket`, all the command reads.
#
# The directory holds a file for each locket, `locket.nix` or a chain's `chain/<name>.nix`, each
# evaluated with nix/options; `modules/<module>/<part>/default.nix`, `{ nixos?; darwin?; }`, with
# `secrets/` and `home/`; and `users/<user>/`, likewise. A host's system is named by the host. An
# app is the flake input of its name.
{ self, platforms }:
inputs:
let
  inherit (self.inputs.nixpkgs) lib;

  directory = "${inputs.self}";

  # The locket's file at `file` evaluated with locket's options; an error names the file.
  evaluate =
    file:
    (lib.evalModules {
      specialArgs = { inherit platforms; };
      modules = [
        ./options
        (lib.setDefaultModuleLocation file (import "${directory}/${file}"))
      ];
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

  # The name-value pairs `pairs` as an attribute set; a name two pairs have fails evaluation.
  unique =
    kind: pairs:
    lib.zipAttrsWith (
      name: values:
      if lib.length values > 1 then
        throw "${kind} `${name}` is declared more than once"
      else
        lib.head values
    ) (map (pair: { ${pair.name} = pair.value; }) pairs);

  # Each locket of the directory by its name, `{ file; config; }`, from `locket.nix` and each
  # `chain/<name>.nix`.
  lockets =
    let
      chain = "${directory}/chain";
      files =
        lib.optional (builtins.pathExists "${directory}/locket.nix") "locket.nix"
        ++ lib.optionals (builtins.pathExists chain) (
          map (name: "chain/${name}") (
            lib.attrNames (
              lib.filterAttrs (name: type: type == "regular" && lib.hasSuffix ".nix" name) (
                builtins.readDir chain
              )
            )
          )
        );
    in
    if files == [ ] then
      throw "the locket's directory has no `locket.nix` or `chain/<name>.nix`"
    else
      unique "locket" (
        map (
          file:
          let
            config = set (evaluate file);
          in
          lib.nameValuePair config.name { inherit file config; }
        ) files
      );

  hostsOf = locket: lockets.${locket}.config.hosts;

  classOf = platform: if lib.hasSuffix "-darwin" platform then "darwin" else "nixos";

  # The Mac whose hypervisor runs `host` as a guest, or null.
  guestOf = host: host.guest.host or null;

  # The guests of the host `name` of the locket `locket`, by name.
  guestsOf = locket: name: lib.filterAttrs (_: host: guestOf host == name) (hostsOf locket);

  # The path below `locket.secretsDirectory` at which a Mac's `nix-darwin` places the credential
  # of its guest `guest`.
  credentialOf = guest: "${guest}.cred";

  # The host that serves the relay of the locket `locket`: its first edge that runs NixOS, by
  # name, as its first edge orders the certificates; null for a locket with none, whose relay the
  # manifest refuses. This is the one place that chooses it: the manifest reads it from the
  # relay's `locket.serve` on the host, and points the relay's name at that host alone.
  relayerOf =
    locket:
    let
      hosts = hostsOf locket;
      relays = name: classOf hosts.${name}.platform == "nixos" && lib.elem "edge" hosts.${name}.roles;
    in
    lib.findFirst relays null (lib.attrNames hosts);

  # A Linux platform's image.
  image = import ./image.nix { inherit self; };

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
  # systems are `composed`, by host: on NixOS the profile `host`, on a Mac the kernel's module, with
  # the kernel enabled, and its name, roles, users, locket and relay; on a Mac with guests, each
  # guest as the hypervisor's `services.hypervisor.guests.<guest>`; on a guest, the hypervisor's
  # guest module; on an edge, the firewall admitting HTTP, HTTPS and every host's `locket.serve`
  # public ports; each part of its `modules` and of its users, refused by the module system where
  # of another class; and, with users, hjem placing their parts' and their own `home/`.
  #
  # A guest's disk is created from its platform's image, and its credential is the systemd
  # credential `locket` that its kernel loads from its ESP (nixos.nix). The command seals the
  # credential to the Mac, whose `nix-darwin` places it at `credentialOf` in
  # `locket.secretsDirectory`, as the Mac's `evaluated` names it. At each activation, the Mac's
  # activation reads it as root and hands a copy to the hypervisor's user, and the hypervisor
  # writes it on the ESP of a disk it creates.
  system =
    locket: of: composed: name: host:
    let
      class = classOf host.platform;
      guests = guestsOf locket name;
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
          {
            nixos = self.nixosModules.host;
            darwin = self.darwinModules.locket;
          }
          .${class}
          (lib.setDefaultModuleLocation of.file {
            nixpkgs.hostPlatform = host.platform;
            networking.hostName = name;
            services.locket.enable = true;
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
        ++ lib.optionals (class == "darwin" && guests != { }) [
          self.inputs.hypervisor.darwinModules.default
          (lib.setDefaultModuleLocation of.file (
            { config, ... }:
            {
              assertions =
                lib.concatMap
                  (
                    option:
                    lib.mapAttrsToList (guest: _: {
                      assertion = !(config.locket.${option} ? "${credentialOf guest}");
                      message = "`locket.${option}.\"${credentialOf guest}\"` is where the credential of the guest `${guest}` is placed";
                    }) guests
                  )
                  [
                    "secrets"
                    "derivedSecrets"
                  ];
              services.hypervisor = {
                enable = true;
                guests = lib.mapAttrs (guest: configured: {
                  inherit (configured.guest) memory disk;
                  image = "${image configured.platform}/base-${configured.platform}.raw.zst";
                  credentials.locket = "${config.locket.secretsDirectory}/${credentialOf guest}";
                }) guests;
              };
            }
          ))
        ]
        ++ lib.optional (class == "nixos" && guestOf host != null) self.inputs.hypervisor.nixosModules.guest
        ++ lib.optional (class == "nixos" && lib.elem "edge" host.roles) (
          lib.setDefaultModuleLocation of.file {
            networking.firewall.allowedTCPPorts = [
              80
              443
            ]
            ++ forwarded;
            locket.relaying = name == relayerOf locket;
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

  # The name of the locket of each host of the directory, by the host's name; a host that two
  # lockets declare fails evaluation, whatever its class.
  named = unique "host" (
    lib.concatLists (
      lib.mapAttrsToList (
        locket: _: map (host: lib.nameValuePair host locket) (lib.attrNames (hostsOf locket))
      ) lockets
    )
  );

  configurations =
    class:
    lib.mapAttrs (host: locket: systems.${locket}.${host}) (
      lib.filterAttrs (host: locket: classOf (hostsOf locket).${host}.platform == class) named
    );

  # The host `host` of the locket `locket` as the command reads it: its system's store path and
  # derivation, its platform, the records of `locket.hostnames`, the forwards of `locket.serve`,
  # the destinations of each unit of `locket.egress`, each sealed file and each derived secret it
  # reads with its owner, `locket.buckets`, the credential of each of its guests, and the ports
  # its own firewall admits. Each file placed in `locket.secretsDirectory` is named by its path
  # below it, which the command uses as given.
  evaluated =
    locket: host:
    let
      inherit (systems.${locket}.${host}) config;
      toplevel = config.system.build.toplevel;
      firewall = config.networking.firewall or { };
      ports = configured: lib.sort lib.lessThan (lib.unique configured);
      below = lib.removePrefix "${config.locket.secretsDirectory}/";
    in
    {
      system = {
        path = toplevel.outPath;
        derivation = toplevel.drvPath;
      };
      platform = config.nixpkgs.hostPlatform.system;
      hostnames = lib.mapAttrs (
        _: hostname: map (record: { inherit (record) type value; }) hostname.records
      ) config.locket.hostnames;
      serve = lib.mapAttrs (
        _: served:
        lib.mapAttrs (_: forward: {
          inherit (forward) port tls proxy;
        }) served.tcp
      ) config.locket.serve;
      egress = lib.mapAttrs (_: unit: unit.to) config.locket.egress;
      secrets = lib.mapAttrs (_: secret: {
        inherit (secret) owner;
        path = below secret.path;
      }) config.locket.secrets;
      derived = lib.mapAttrs (_: secret: {
        inherit (secret) owner;
        path = below secret.path;
      }) config.locket.derivedSecrets;
      buckets = lib.mapAttrs (_: bucket: {
        inherit (bucket) vendor account directory;
        path = below bucket.directory;
      }) config.locket.buckets;
      credentials = lib.mapAttrs (guest: _: credentialOf guest) (guestsOf locket host);
      firewall = {
        tcp = ports (firewall.allowedTCPPorts or [ ]);
        udp = ports (firewall.allowedUDPPorts or [ ]);
      };
    };

  # The app `name` of the locket `locket` as the command reads it: its input's source in the
  # store, and its package `default`'s store path and derivation on each platform a builder builds.
  app =
    locket: name: _:
    let
      input = inputs.${name} or (throw "no flake input `${name}` for the app `${name}`");
      builders = lib.unique (
        lib.concatMap (host: host.builds) (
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
    image = image system;
  });
  # Each locket's file as evaluated, each host as evaluated, and each app's input, by locket; a
  # host that two lockets declare fails its evaluation.
  locket = lib.deepSeq named {
    lockets = lib.mapAttrs (_: of: of.config) lockets;
    hosts = lib.mapAttrs (
      locket: _: lib.mapAttrs (host: _: evaluated locket host) (hostsOf locket)
    ) lockets;
    apps = lib.mapAttrs (locket: of: lib.mapAttrs (app locket) of.config.apps) lockets;
  };
}
