# `lib.mkFlake`: the outputs of the flake of a locket, from its configuration.
#
# - `locket`: the configuration, as `nix eval --json .#locket` prints it.
# - `legacyPackages.<platform>.hosts.<name>` and `….apps.<name>`: a JSON file with the host's `System` or the app's
#   `App`, as `nix build .#hosts.<name>` builds it. Secrets and components are store paths.
# - `nixosConfigurations.<name>` and `darwinConfigurations.<name>`.
{
  self,
  nixpkgs,
  nix-darwin,
  hjem,
  ...
}:
{ inputs }:
module:
let
  inherit (nixpkgs) lib;
  root = inputs.self.outPath;

  inherit
    (lib.evalModules {
      modules = [
        ./options.nix
        module
      ];
    })
    config
    ;

  # The path `<directory>/<name>.nix` or `<directory>/<name>`, which the host `host` imports.
  imported =
    host: directory: name:
    lib.findFirst lib.pathExists
      (throw "host `${host}`: there is no `${directory}/${name}`: add `${directory}/${name}.nix`")
      [
        "${root}/${directory}/${name}.nix"
        "${root}/${directory}/${name}/default.nix"
      ];

  # The files `<directory>/<name>.secret`, by name, each a store path of its own.
  secretsIn =
    directory:
    lib.mapAttrs'
      (file: _: {
        name = lib.removeSuffix ".secret" file;
        value = "${builtins.path {
          name = file;
          path = "${root}/${directory}/${file}";
        }}";
      })
      (
        lib.filterAttrs (file: _: lib.hasSuffix ".secret" file) (
          lib.optionalAttrs (lib.pathExists "${root}/${directory}") (builtins.readDir "${root}/${directory}")
        )
      );

  # The secrets of the modules of a host, by `<module>/<name>`.
  secretsOf =
    host:
    lib.concatMapAttrs (module: lib.mapAttrs' (secret: lib.nameValuePair "${module}/${secret}")) (
      lib.genAttrs host.modules (module: secretsIn "modules/${module}")
    );

  # The files below `<directory>/home`, by their path in a home directory, as `hjem.users.<name>.files` has them.
  homeIn =
    directory:
    let
      home = builtins.path {
        name = "home";
        path = "${root}/${directory}/home";
      };
    in
    lib.optionalAttrs (lib.pathExists "${root}/${directory}/home") (
      lib.genAttrs' (lib.filesystem.listFilesRecursive home) (file: {
        name = builtins.unsafeDiscardStringContext (lib.removePrefix "${home}/" file);
        value.source = file;
      })
    );

  isDarwin = host: lib.hasSuffix "-darwin" host.platform;

  system =
    name: host:
    (if isDarwin host then nix-darwin.lib.darwinSystem else lib.nixosSystem) {
      # A host does not depend on the apps.
      specialArgs.inputs = removeAttrs inputs (lib.attrNames config.apps);
      modules = [
        {
          networking.hostName = name;
          nixpkgs.hostPlatform = host.platform;
        }
      ]
      ++ map (imported name "modules") host.modules
      ++ map (imported name "users") host.users
      ++ [
        (if isDarwin host then ./darwin.nix else ./host.nix)
        {
          services.locket = {
            package = lib.mkDefault self.packages.${host.platform}.default;
            secrets = secretsOf host;
          }
          // lib.optionalAttrs (!isDarwin host) { inherit (host) public; };
        }
      ]
      ++ lib.optionals (host.users != [ ]) [
        hjem.${if isDarwin host then "darwinModules" else "nixosModules"}.default
        {
          hjem.users = lib.genAttrs host.users (user: {
            files = lib.mkMerge (
              map homeIn ([ "users/${user}" ] ++ map (module: "modules/${module}") host.modules)
            );
          });
        }
      ];
    };
  systems = lib.mapAttrs system config.hosts;

  hostOf = name: host: {
    path = systems.${name}.config.system.build.toplevel;
    secrets = secretsOf host;
    inherit (host) public;
    addresses = systems.${name}.config.services.locket.addresses or { };
    records = systems.${name}.config.services.locket.records or [ ];
  };

  # The address of an app, which no other app has. It is private, or a host is public.
  addressOf =
    name: address:
    let
      host = lib.head (lib.splitString "/" address);
      isPrivate = host == "localhost" || lib.hasSuffix ".localhost" host;
      others = lib.attrNames (
        lib.filterAttrs (other: app: other != name && app.address or null == address) config.apps
      );
    in
    if !isPrivate && !lib.any (host: host.public) (lib.attrValues config.hosts) then
      throw "app `${name}` has the address `${address}`, and no host is public: set `public = true` on a host"
    else if others != [ ] then
      throw "the apps `${name}` and `${lib.head others}` have the address `${address}`: change one of them"
    else
      address;

  appOf =
    platform: name: app:
    let
      source = inputs.${name} or (throw "app `${name}`: the flake has no input `${name}`: add it");
    in
    {
      inherit (app) hosts;
      component =
        source.packages.${platform}.default
          or (throw "app `${name}`: its flake has no component: set `packages.${platform}.default`");
      settings =
        removeAttrs app [ "hosts" ]
        // lib.optionalAttrs (app ? address) { address = addressOf name app.address; };
      secrets = secretsIn "apps/${name}";
    };
in
{
  locket = config;
  legacyPackages = lib.mapAttrs (
    platform: pkgs:
    let
      json = lib.mapAttrs (name: value: pkgs.writeText "${name}.json" (builtins.toJSON value));
    in
    {
      hosts = json (lib.mapAttrs hostOf config.hosts);
      apps = json (lib.mapAttrs (appOf platform) config.apps);
    }
  ) nixpkgs.legacyPackages;
  nixosConfigurations = lib.filterAttrs (name: _: !isDarwin config.hosts.${name}) systems;
  darwinConfigurations = lib.filterAttrs (name: _: isDarwin config.hosts.${name}) systems;
}
