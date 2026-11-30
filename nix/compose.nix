# lib.compose: a host's system from its configuration and infra's tree.
#
# The configuration is build's, read with builtins.fromTOML. Its platform is nixpkgs.hostPlatform
# and decides the host's class, the module system's name for the modules a system evaluates: a
# Linux platform composes a NixOS system through nixpkgs' eval-config.nix, and a Darwin platform a
# darwin system through nix-darwin's. For both classes its name is the hostname; its nixpkgs pin
# is the package set the system builds from; its modules are imported from infra, each given
# `inputs`, the outputs of each flake its fragments state, evaluated from its pin; and its packages
# are installed. belmont's own packages are this flake's.
#
# A NixOS host's name is absent for the base system; its state-version is system.stateVersion; its
# managed files become tmpfiles rules; its emulated systems run under binfmt; and its `process`
# table is services.belmont's, what the host's process reads: the process's users become normal
# users, and its files, each a secret, become tmpfiles rules too. Every closure holds the
# belmont-nixos of the belmont that evaluated it.
#
# A darwin host's nix-darwin pin is the nix-darwin that evaluates it, as nix-darwin's flake calls
# its eval-config.nix; its process's users are accounts of the Mac with their homes below /Users;
# and its managed files that link to the store are placed by nix-darwin's activation. Its
# system.stateVersion is infra's.
#
# TOML has no null, so the base system's configuration omits its name. Infra is read one file at
# a time, so the system changes only with the files its configuration names.
{ self }:
host: infra:
let
  nixpkgs = builtins.fetchTree host.nixpkgs;
  lib = import "${nixpkgs}/lib";
  name = host.name or null;
  class = if (lib.systems.elaborate host.platform).isDarwin then "darwin" else "nixos";

  # Each input the host's fragments state, by name: the flake's outputs, evaluated from its locked
  # reference as nix evaluates a locked flake, lazily and purely.
  inputs = builtins.mapAttrs (_: builtins.getFlake) host.inputs;

  # One file or directory of infra, alone in the store. The name is constant, since a store name
  # refuses the leading period a managed file's name may carry.
  source =
    path:
    builtins.path {
      path = "${infra}/${path}";
      name = "source";
    };

  # The module at `path` of infra. A fragment holds three modules, `system` for every class,
  # `nixos` for NixOS hosts and `darwin` for darwin hosts, and its `inputs`, which belmont reads
  # and pins. The host's class imports `system` and its own; any other key is refused by name.
  module =
    path:
    let
      fragment = import (source path);
      others = lib.subtractLists [ "system" "nixos" "darwin" "inputs" ] (lib.attrNames fragment);
    in
    if others != [ ] then
      throw "infra's `${path}` states ${lib.concatStringsSep ", " others} beside its modules `system`, `nixos` and `darwin` and its `inputs`"
    else
      {
        _file = path;
        imports = [
          (fragment.system or { })
          (fragment.${class} or { })
        ];
      };

  # The configuration's fields that are the same options in both classes.
  options =
    { pkgs, ... }:
    {
      nixpkgs.hostPlatform = host.platform;
      nixpkgs.overlays = [ self.overlays.default ];
      networking.hostName = lib.mkIf (name != null) name;
      environment.systemPackages = map (
        package:
        pkgs.${package} or (throw "infra names the package `${package}`, which nixpkgs does not define")
      ) host.packages;
    };

  # A managed file's tmpfiles rules: a `d` rule for each directory on the way to it, owned as the
  # file is, and an `L+` rule linking it to its store copy, or for a secret, to the secret the
  # host's process opens at the destination below the link `secrets`. One directory
  # stated by two files must state one mode and owner.
  rules =
    secrets: file:
    lib.listToAttrs (
      map (
        directory:
        lib.nameValuePair directory.path {
          d = {
            inherit (directory) mode;
            user = file.owner;
            inherit (file) group;
          };
        }
      ) file.directories
    )
    // lib.optionalAttrs (file ? source) {
      ${file.destination}."L+".argument = "${source file.source}";
    }
    // lib.optionalAttrs (file ? secret) {
      ${file.destination}."L+".argument = "${secrets}${file.destination}";
    };

  # A managed file's activation commands on darwin, where tmpfiles rules have no reader: each
  # directory on the way to it, owned as the file is, then a link to its store copy in place of
  # whatever file the destination held.
  commands =
    file:
    lib.concatMapStrings (directory: ''
      install -d -m ${directory.mode} -o ${file.owner} -g ${file.group} ${lib.escapeShellArg directory.path}
    '') file.directories
    + ''
      ln -sfnT ${source file.source} ${lib.escapeShellArg file.destination}
    '';

  classes = {
    nixos = import "${nixpkgs}/nixos/lib/eval-config.nix" {
      system = null;
      specialArgs = { inherit inputs; };
      modules = [
        ./nixos/boot.nix
        ./nixos/filesystem.nix
        ./nixos/image.nix
        ./nixos/belmont.nix
        options
        (
          { config, ... }:
          {
            # The kernel takes the name from systemd-sysctl, which a switch restarts when its
            # configuration changes, so a host converged from the base system runs under its name.
            boot.kernel.sysctl."kernel.hostname" = lib.mkIf (name != null) name;
            system.stateVersion = host.state-version;
            users.users = lib.genAttrs host.process.users (_: {
              isNormalUser = true;
            });
            systemd.tmpfiles.settings.belmont = lib.mkMerge (
              map (rules config.services.belmont.secrets) (host.files ++ host.process.files)
            );
            boot.binfmt.emulatedSystems = host.emulated-systems;
            services.belmont = {
              enable = true;
              inherit (host) process;
            };
          }
        )
      ]
      ++ map module host.modules;
    };

    darwin =
      let
        nix-darwin = builtins.fetchTree host.nix-darwin;
      in
      import "${nix-darwin}/eval-config.nix" {
        inherit lib;
        specialArgs = { inherit inputs; };
        modules = [
          options
          {
            # What nix-darwin's flake states of a system it evaluates from pinned sources.
            nixpkgs.source = nixpkgs;
            nixpkgs.flake.source = lib.mkDefault nixpkgs.outPath;
            system.checks.verifyNixPath = lib.mkDefault false;
            system.darwinRevision = lib.mkIf (nix-darwin ? rev) nix-darwin.rev;
            users.users = lib.genAttrs host.process.users (user: {
              home = "/Users/${user}";
            });
            system.activationScripts.postActivation.text = lib.concatMapStrings commands host.files;
          }
        ]
        ++ map module host.modules;
      };
  };
in
classes.${class}
