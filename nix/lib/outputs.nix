# lib.outputs: the outputs of a locket's flake, whose `flake.nix` is
#
#   {
#     inputs.locket.url = "github:something-in-reality/locket";
#     outputs = inputs: inputs.locket.lib.outputs inputs;
#   }
#
# with each input its modules take. The flake's directory is the locket's: `locket.toml`, or a
# chain's `chain/<name>.toml`; `modules/<module>/`; `users/<user>/`. The outputs are nix's standard
# ones, `nixosConfigurations` and `darwinConfigurations`: each host's system, by the host's name,
# or in a chain by `<locket>/<host>` where another locket of the chain states a host of that name.
#
# A host's system is nixpkgs' `nixosSystem` or nix-darwin's `darwinSystem`, by its platform's
# class, of: locket's module of the class (`nixosModules.default`, `darwinModules.default`); its
# name, platform and roles as the file states them, its locket's name and relay, each of its users
# as an account of its class, and the ports its vendor's firewall admits; the module of each class
# of each part its `modules` names, and of each of its users' part, `users/<user>`, each given its
# class as `_class`, so the module system refuses a part's module of another class or of a class
# that is none; and each file of those parts' `home/`, placed in the home of each of its users, and
# of a user's `home/`, placed in that user's. Every module takes `inputs`, the flake's inputs.
#
# `deploy` reads of each configuration `config.system.build.toplevel.drvPath`, the host's system,
# and `config.locket.requirements`, what it asks of locket.
{ self }:
inputs:
let
  inherit (self.inputs.nixpkgs) lib;

  # The locket's directory, in the store.
  directory = "${inputs.self}";

  # The TOML file `relative` of the locket's directory.
  read = relative: builtins.fromTOML (builtins.readFile "${directory}/${relative}");

  # The lockets of the directory, by name, each as `{ file; relay; hosts; }`: the locket of
  # `locket.toml`, by its `[locket] name`, or each locket of a chain, `chain/<name>.toml`, by its
  # stem.
  lockets =
    let
      single = builtins.pathExists "${directory}/locket.toml";
      chained = builtins.pathExists "${directory}/chain";
      stated = file: {
        inherit file;
        relay = (read file).locket.relay or null;
        hosts = (read file).hosts or { };
      };
      files = lib.filterAttrs (name: type: type == "regular" && lib.hasSuffix ".toml" name) (
        builtins.readDir "${directory}/chain"
      );
    in
    if single && chained then
      throw "the locket's directory holds `locket.toml` and `chain/`: expected one"
    else if single then
      { ${(read "locket.toml").locket.name} = stated "locket.toml"; }
    else if chained then
      lib.mapAttrs' (
        name: _: lib.nameValuePair (lib.removeSuffix ".toml" name) (stated "chain/${name}")
      ) files
    else
      throw "the locket's directory holds no `locket.toml` or `chain/`";

  # The lockets that state each host's name, by the name.
  stating = lib.zipAttrs (
    lib.mapAttrsToList (locket: stated: lib.mapAttrs (_: _: locket) stated.hosts) lockets
  );

  # The name of the configuration of the host `host` of the locket `locket`: the host's, or
  # `<locket>/<host>` where another locket states a host of that name.
  named = locket: host: if lib.length stating.${host} > 1 then "${locket}/${host}" else host;

  # The class of the systems of `platform`.
  classOf = platform: if lib.hasSuffix "-darwin" platform then "darwin" else "nixos";

  # The parts the entry `entry` of a host's `modules` names, each by its path in the locket's
  # directory. A part is a directory that holds `default.nix`, or a file `<part>.nix`. The entry
  # `<module>/<part>` names that part of `modules/<module>/`; the entry `<module>` names each part
  # of it.
  parts =
    entry:
    let
      path = "${directory}/modules/${entry}";
      isPart =
        name: type:
        (type == "regular" && lib.hasSuffix ".nix" name)
        || (type == "directory" && builtins.pathExists "${path}/${name}/default.nix");
    in
    if lib.hasInfix "/" entry then
      if builtins.pathExists "${path}/default.nix" then
        [ "modules/${entry}" ]
      else if builtins.pathExists "${path}.nix" then
        [ "modules/${entry}.nix" ]
      else
        throw "no part `${entry}`: expected `modules/${entry}/default.nix` or `modules/${entry}.nix`"
    else if builtins.pathExists path then
      map (name: "modules/${entry}/${name}") (
        lib.attrNames (lib.filterAttrs isPart (builtins.readDir path))
      )
    else
      throw "no module `${entry}`: expected the directory `modules/${entry}`";

  # The modules of a system of `class` of the part `relative`, `{ nixos?; darwin?; }`: its module of
  # `class`, and each of an attribute that names no class, each given its attribute's name as its
  # `_class`, which the module system refuses. The part is copied to the store alone, a directory
  # less its `home/` and `secrets/`, so a system changes only with the parts it takes and the files
  # they name. A part that states no module of `class` gives none.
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
      stated = import source;
      taken = lib.filterAttrs (
        name: _:
        name == class
        || !lib.elem name [
          "nixos"
          "darwin"
        ]
      ) stated;
    in
    if !builtins.pathExists path then
      throw "no part `${relative}`"
    else
      lib.mapAttrsToList (
        name: module:
        lib.setDefaultModuleLocation relative {
          _class = name;
          imports = [ module ];
        }
      ) taken;

  # Each file below the `home/` of the part `relative`, as `{ path; from; source; }`: its path
  # below a home, its path in the locket's directory, and its own copy in the store. A part that is
  # a file has none.
  home =
    relative:
    let
      root = "${directory}/${relative}/home";
    in
    lib.optionals (builtins.pathExists root) (
      map (
        file:
        let
          path = builtins.unsafeDiscardStringContext (lib.removePrefix "${root}/" (toString file));
        in
        {
          inherit path;
          from = "${relative}/home/${path}";
          source = builtins.path {
            path = file;
            name = "source";
          };
        }
      ) (lib.filesystem.listFilesRecursive root)
    );

  # The module that places `file` of `home` in the home of `user`.
  placed =
    user: file:
    lib.setDefaultModuleLocation file.from {
      hjem.users.${user}.files.${file.path}.source = file.source;
    };

  # The ports the vendor's firewall of the host `host` admits, of the locket whose systems are
  # `composed`, by host: on the edge, HTTP and HTTPS, which `reverse-proxy` listens on, each port
  # of every host's `locket.ingress`, which it forwards, and the UDP port of the host's endpoint;
  # on any other host, none. The relay's module adds its own port on an edge (relay.nix).
  firewall =
    composed: host:
    { config, ... }:
    let
      edge = lib.elem "edge" host.roles;
      forwarded = lib.concatMap (
        other:
        lib.concatMap (network: map lib.toInt (lib.attrNames network.ports)) (
          lib.attrValues other.config.locket.ingress
        )
      ) (lib.attrValues composed);
    in
    {
      locket.requirements.firewall = {
        tcp = lib.optionals edge (
          [
            80
            443
          ]
          ++ forwarded
        );
        udp = lib.optionals edge [ config.locket.port ];
      };
    };

  # The system of the host `name`, which the locket `locket`, `stated`, states as `host`, of the
  # locket whose systems are `composed`, by host.
  system =
    locket: stated: composed: name: host:
    let
      inherit (stated) file;
      class = classOf host.platform;
      compose =
        {
          nixos = self.inputs.nixpkgs.lib.nixosSystem;
          darwin = self.inputs.nix-darwin.lib.darwinSystem;
        }
        .${class};
      # The parts the host's `modules` name, and its users' parts.
      taken = lib.concatMap parts host.modules;
      users = map (user: "users/${user}") host.users;
    in
    compose {
      specialArgs = { inherit inputs; };
      modules = [
        self."${class}Modules".default
        (lib.setDefaultModuleLocation file {
          nixpkgs.hostPlatform = host.platform;
          networking.hostName = name;
          locket.roles = host.roles;
          locket.name = locket;
          locket.relay = stated.relay;
          users.users = lib.genAttrs host.users (
            user:
            {
              nixos.isNormalUser = lib.mkDefault true;
              darwin.home = lib.mkDefault "/Users/${user}";
            }
            .${class}
          );
        })
        (lib.setDefaultModuleLocation file (firewall composed host))
      ]
      ++ lib.concatMap (part class) (taken ++ users)
      ++ lib.concatMap (
        relative: lib.concatMap (file: map (user: placed user file) host.users) (home relative)
      ) taken
      ++ lib.concatMap (user: map (placed user) (home "users/${user}")) host.users;
    };

  # The systems of each locket, by the locket's name and then the host's.
  systems = lib.mapAttrs (
    locket: stated:
    let
      composed = lib.mapAttrs (system locket stated composed) stated.hosts;
    in
    composed
  ) lockets;

  # The configurations of `class`, by name.
  configurations =
    class:
    lib.listToAttrs (
      lib.concatLists (
        lib.mapAttrsToList (
          locket: stated:
          lib.mapAttrsToList (host: _: lib.nameValuePair (named locket host) systems.${locket}.${host}) (
            lib.filterAttrs (_: host: classOf host.platform == class) stated.hosts
          )
        ) lockets
      )
    );
in
{
  nixosConfigurations = configurations "nixos";
  darwinConfigurations = configurations "darwin";
}
