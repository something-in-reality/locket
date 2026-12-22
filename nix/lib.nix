# lib.outputs: a locket's directory as its flake's outputs, each host's system, each Linux
# platform's image, and `locket`, all the command reads.
#
# The directory holds `locket.nix`, with the file `hosts/<host>.nix` of each host and
# `accounts/<vendor>.nix` of each vendor's accounts, evaluated with nix/options;
# `modules/<module>/<part>/default.nix`, `{ nixos?; darwin?; }`, with `secrets/` and `home/`; and
# `users/<user>/`, likewise. A host's system is named by the host. An app is the flake input of its
# name.
{ self, platforms }:
inputs:
let
  inherit (self.inputs.nixpkgs) lib;

  directory = "${inputs.self}";

  # `value` without the options not set.
  set =
    value:
    if lib.isAttrs value then
      lib.mapAttrs (_: set) (lib.filterAttrs (_: option: option != null) value)
    else if lib.isList value then
      map set value
    else
      value;

  # The locket's files as modules of its options: `locket.nix`, and each `<name>.nix` of `hosts/`
  # and of `accounts/` as the option of its directory and its name. An error names the file.
  files =
    let
      below =
        option:
        let
          path = "${directory}/${option}";
          entries = lib.optionalAttrs (builtins.pathExists path) (builtins.readDir path);
          named = lib.filterAttrs (name: type: type == "regular" && lib.hasSuffix ".nix" name) entries;
        in
        map (
          file:
          lib.setDefaultModuleLocation "${option}/${file}" {
            ${option}.${lib.removeSuffix ".nix" file} = import "${path}/${file}";
          }
        ) (lib.attrNames named);
    in
    if builtins.pathExists "${directory}/locket.nix" then
      [ (lib.setDefaultModuleLocation "locket.nix" (import "${directory}/locket.nix")) ]
      ++ below "hosts"
      ++ below "accounts"
    else
      throw "the locket's directory has no `locket.nix`";

  # The locket, as its files configure it.
  locket =
    set
      (lib.evalModules {
        specialArgs = { inherit platforms; };
        modules = [ ./options ] ++ files;
      }).config;

  inherit (locket) hosts;

  classOf = platform: if lib.hasSuffix "-darwin" platform then "darwin" else "nixos";

  # The Mac whose hypervisor runs `host` as a guest, or null.
  guestOf = host: host.machine.hypervisor.host or null;

  # The guests of the host `name`, by name.
  guestsOf = name: lib.filterAttrs (_: host: guestOf host == name) hosts;

  # The path below `locket.secretsDirectory` at which a Mac's `nix-darwin` places the credential
  # of its guest `guest`.
  credentialOf = guest: "${guest}.cred";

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

  # The system of the host `name`, configured as `host`: on NixOS the profile `host`, on a Mac the
  # kernel's module, with the kernel enabled, and its name, users, locket and relay; on a Mac with
  # guests, each guest as the hypervisor's `services.hypervisor.guests.<guest>`; on a guest, the
  # hypervisor's guest module; on the edge, where it runs NixOS, the relay, and the firewall
  # admitting HTTP, HTTPS and every host's `locket.serve` public ports; each part of its `modules`
  # and of its users, refused by the module system where of another class; and, with users, hjem
  # placing their parts' and their own `home/`.
  #
  # A guest's disk is created from its platform's image, and its credential is the systemd
  # credential `locket` that its kernel loads from its ESP (nixos.nix). The command seals the
  # credential to the Mac, whose `nix-darwin` places it at `credentialOf` in
  # `locket.secretsDirectory`, as the Mac's `evaluated` names it. At each activation, the Mac's
  # activation reads it as root and hands a copy to the hypervisor's user, and the hypervisor
  # writes it on the ESP of a disk it creates.
  system =
    name: host:
    let
      class = classOf host.platform;
      # The file that a module of locket's own names in an error.
      file = "hosts/${name}.nix";
      guests = guestsOf name;
      taken = lib.concatMap parts host.modules;
      # The public ports of every host's served hostnames, which an edge serves.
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
        ++ lib.optionals (class == "darwin" && guests != { }) [
          self.inputs.hypervisor.darwinModules.default
          (lib.setDefaultModuleLocation file (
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
                  inherit (configured.machine.hypervisor) memory disk;
                  image = "${image configured.platform}/base-${configured.platform}.raw.zst";
                  credentials.locket = "${config.locket.secretsDirectory}/${credentialOf guest}";
                }) guests;
              };
            }
          ))
        ]
        ++ lib.optional (class == "nixos" && guestOf host != null) self.inputs.hypervisor.nixosModules.guest
        ++ lib.optional (class == "nixos" && name == locket.edge or null) (
          lib.setDefaultModuleLocation file {
            networking.firewall.allowedTCPPorts = [
              80
              443
            ]
            ++ forwarded;
            locket.relaying = true;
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

  systems = lib.mapAttrs system hosts;

  configurations =
    class: lib.filterAttrs (host: _: classOf hosts.${host}.platform == class) systems;

  # The host whose system is `system` as the command reads it: its system's store path and
  # derivation, its platform, the records of `locket.hostnames`, the forwards of `locket.serve`, the
  # destinations of each unit of `locket.egress`, each sealed file and each derived secret it reads
  # with its owner, `locket.buckets`, the credential of each of its guests, and the ports its own
  # firewall admits. Each file placed in `locket.secretsDirectory` is named by its path below it,
  # which the command uses as given.
  evaluated =
    host: system:
    let
      inherit (system) config;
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
      credentials = lib.mapAttrs (guest: _: credentialOf guest) (guestsOf host);
      firewall = {
        tcp = ports (firewall.allowedTCPPorts or [ ]);
        udp = ports (firewall.allowedUDPPorts or [ ]);
      };
    };

  # The app `name` as the command reads it: its input's source in the store, and its package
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
      source = input.outPath;
      package = {
        path = package.outPath;
        derivation = package.drvPath;
      };
      inherit platform;
    };
in
{
  nixosConfigurations = configurations "nixos";
  darwinConfigurations = configurations "darwin";
  packages = lib.genAttrs (lib.filter (lib.hasSuffix "-linux") platforms) (system: {
    image = image system;
  });
  # The locket as its files configure it, each host as evaluated, and each app's input.
  locket = {
    inherit locket;
    hosts = lib.mapAttrs evaluated systems;
    apps = lib.mapAttrs app locket.apps;
  };
}
