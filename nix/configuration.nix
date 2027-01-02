# `lib.mkFlake`: the outputs of the flake of a locket, from its configuration.
#
# - `locket`: the configuration, as `nix eval --json .#locket` prints it.
# - `secrets`: the secrets of all hosts, by their paths below `/run/secrets`.
# - `legacyPackages.<platform>`: the descriptions `hosts.<name>`, `apps.<name>` and `providers.<name>`, as `locket` on this
#   platform deploys them. Systems, secrets and components are store paths. `descriptions` has the files with them, which
#   `locket` reads. Nix expects programs in the output `apps` of a flake.
# - `packages.<platform>.default`: `locket`, which deploys this configuration.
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
        ./providers.nix
        { providers = accounts; }
        module
      ];
    })
    config
    ;

  # The path `<directory>/<name>.nix` or `<directory>/<name>/default.nix`, or `otherwise` if there is none.
  found =
    otherwise: directory: name:
    lib.findFirst lib.pathExists otherwise [
      "${root}/${directory}/${name}.nix"
      "${root}/${directory}/${name}/default.nix"
    ];
  # The path that the host `host` imports.
  imported =
    host: directory: name:
    found
      (throw "host `${host}`: there is no `${directory}/${name}`: add `${directory}/${name}.nix`, or run `git add` if it exists")
      directory
      name;

  entriesIn =
    directory:
    lib.optionalAttrs (lib.pathExists "${root}/${directory}") (builtins.readDir "${root}/${directory}");

  # What `accounts/` declares, by the name of the provider.
  accounts = lib.concatMapAttrs (
    entry: _:
    let
      name = lib.removeSuffix ".nix" entry;
      file = found null "accounts" name;
    in
    if file != null then
      { ${name}.resources = import file; }
    else
      # r[provider.token]
      lib.throwIf (lib.pathExists "${root}/accounts/${name}/token.secret")
        "there is `accounts/${name}/token.secret`, and no `accounts/${name}/default.nix`: add it, run `git add` if it exists, or remove the token"
        { }
  ) (entriesIn "accounts");
  machinesOfCloud = config.providers.google-cloud.resources.machines or { };

  # The files `<directory>/<name>.secret`, by name, each a store path of its own.
  secretsIn =
    directory:
    lib.mapAttrs' (file: _: {
      name = lib.removeSuffix ".secret" file;
      value = "${builtins.path {
        name = file;
        path = "${root}/${directory}/${file}";
      }}";
    }) (lib.filterAttrs (file: _: lib.hasSuffix ".secret" file) (entriesIn directory));

  # The secrets with the files `<directory>/<name>/*.secret`, as `services.locket.secrets` has them.
  sealedIn =
    directory: name: secret:
    lib.mapAttrs' (file: path: lib.nameValuePair "${name}/${file}" (secret // { file = path; })) (
      secretsIn "${directory}/${name}"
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
          services.locket = {
            inherit (host) users;
            secrets = lib.mkMerge (
              map (module: sealedIn "modules" module { }) host.modules
              ++ map (user: sealedIn "users" user { owner = user; }) host.users
            );
          };
        }
      ]
      ++ map (imported name "modules") host.modules
      ++ map (imported name "users") host.users
      ++ [
        (
          let
            packages = self.packages.${host.platform};
          in
          if isDarwin host then
            import ./darwin.nix {
              inherit packages;
              inherit (host) public;
            }
          else
            import ./host.nix {
              package = packages.default;
              inherit (host) public;
              # r[address.published]
              port = if machinesOfCloud ? ${name} then 3341 else null;
            }
        )
      ]
      ++ [
        (import ./guests.nix {
          isDarwin = isDarwin host;
          definitionsFor =
            guest:
            if config.hosts.${guest}.platform != host.platform then
              throw "guest `${guest}` of host `${name}`: set `hosts.${guest}.platform` to `${host.platform}`"
            else
              (import ./image.nix {
                inherit self;
                pkgs = nixpkgs.legacyPackages.${host.platform};
              }).config.system.build.definitions;
        })
      ]
      ++ lib.optional (machinesOfCloud ? ${name}) ./google-cloud.nix
      ++ lib.optional (!isDarwin host) ./state.nix
      ++ lib.optional (lib.elem name config.log.mirrors) (
        import ./mirror.nix { isDarwin = isDarwin host; }
      )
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

  # The options that declare the machine of a host, by the name of the host.
  machines = lib.zipAttrs (
    lib.mapAttrsToList (
      name: system: lib.mapAttrs (_: _: "`guests` of `${name}`") system.config.services.locket.guests
    ) systems
    ++ [ (lib.mapAttrs (_: _: "`machines` of `accounts/google-cloud`") machinesOfCloud) ]
  );
  # r[guest.one]
  checked = lib.mapAttrs (
    name: options:
    if !(config.hosts ? ${name}) then
      throw "${lib.head options}: there is no host `${name}`: add `hosts.${name}`"
    else if lib.elem "`guests` of `${name}`" options then
      throw "host `${name}` is its own guest: remove it"
    else if lib.length options > 1 then
      throw "host `${name}` is in ${lib.concatStringsSep " and in " options}: remove all but one"
    else
      null
  ) machines;

  hostOf = name: host: {
    path = systems.${name}.config.system.build.toplevel;
    inherit (host) public;
    inherit (systems.${name}.config.services.locket) addresses records secrets;
    saves =
      lib.optional (systems.${name}.config.services.locket.state != [ ]) name
      ++ lib.optional (lib.elem name config.log.mirrors) "${name}/mirror";
    derivation = systems.${name}.config.system.build.toplevel.drvPath;
  };

  built = component: {
    inherit component;
    derivation = component.drvPath;
  };
  # The component of the flake input `name`.
  componentOf =
    platform: owner: name:
    let
      source = inputs.${name} or (throw "${owner}: the flake has no input `${name}`: add it");
    in
    built (
      source.packages.${platform}.default
        or (throw "${owner}: its flake has no component: set `packages.${platform}.default`")
    );

  appOf =
    platform: name: app:
    componentOf platform "app `${name}`" name
    // {
      inherit (app) hosts;
      settings = removeAttrs app [ "hosts" ];
      secrets = secretsIn "apps/${name}";
    };

  providerOf =
    platform: name: provider:
    provider
    // (
      if self.packages.${platform} ? ${name} then
        built self.packages.${platform}.${name}
      else
        componentOf platform "provider `${name}`" name
    );
  secrets = lib.concatMapAttrs (_: it: it.config.services.locket.secrets) systems;
  describe = lib.mapAttrs (import ./describe.nix);
in
{
  locket = config;
  inherit secrets;
  # r[deploy.program]
  packages = lib.mapAttrs (_: packages: { inherit (packages) default; }) self.packages;
  legacyPackages = lib.mapAttrs (platform: packages: rec {
    descriptions =
      describe {
        locket = config;
        inherit secrets apps providers;
      }
      // {
        hosts = describe hosts;
      };
    hosts = lib.mapAttrs hostOf config.hosts;
    # `locket deploy` evaluates them first, before it makes a machine.
    providers = lib.deepSeq checked (lib.mapAttrs (providerOf platform) config.providers);
    apps = lib.attrsets.unionOfDisjoint (lib.mapAttrs (appOf platform) config.apps) {
      # r[switch.newest]
      switch = built packages.switch // {
        hosts = lib.attrNames config.hosts;
        settings = { };
        secrets = { };
      };
    };
  }) self.packages;
  nixosConfigurations = lib.filterAttrs (name: _: !isDarwin config.hosts.${name}) systems;
  darwinConfigurations = lib.filterAttrs (name: _: isDarwin config.hosts.${name}) systems;
}
