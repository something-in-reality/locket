# lib.compose: a host's system from its configuration and infra's tree.
#
# The configuration is build's, read with builtins.fromTOML. Its platform is nixpkgs.hostPlatform
# and decides the host's class, the module system's name for the modules a system evaluates: a
# Linux platform composes a NixOS system through nixpkgs' eval-config.nix, and a Darwin platform a
# darwin system through nix-darwin's. For both classes its name is the hostname; its nixpkgs pin
# is the package set the system builds from; its modules are imported from infra, each given
# `inputs`, the outputs of each flake its fragments state, evaluated from its pin; and its packages
# are installed. belmont's own packages are this flake's. Its `process` table is services.belmont's,
# what the host's process reads. Each managed file, and each of the process's files, a secret,
# lies in the home of one of the host's users and is hjem's: a link to its store copy or to its
# opened secret, which hjem's linker places and removes once infra no longer names it. Every
# closure holds the host process of the belmont that evaluated it.
#
# A NixOS host's name is absent for the base system; its state-version is system.stateVersion; its
# emulated systems run under binfmt; the process's users become normal users; and a guest mounts
# the shares its hypervisor offers.
#
# A darwin host's nix-darwin pin is the nix-darwin that evaluates it, as nix-darwin's flake calls
# its eval-config.nix; its process's users are accounts of the Mac with their homes below /Users;
# and its guests run under services.belmont. Its system.stateVersion and system.primaryUser, which
# hjem's launchd agent requires, are infra's.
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

  # The folders a guest mounts from its hypervisor, as the hypervisor's guest daemon offers them.
  shares = import ./shares.nix lib;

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
      # What lib.nixosSystem and nix-darwin's flake state: the registry and NIX_PATH name the pin.
      nixpkgs.flake.source = lib.mkDefault nixpkgs.outPath;
      networking.hostName = lib.mkIf (name != null) name;
      environment.systemPackages = map (
        package:
        pkgs.${package} or (throw "infra names the package `${package}`, which nixpkgs does not define")
      ) host.packages;
    };

  # Each managed file as hjem's, under its owner, one of the host's users: the path below the
  # owner's home, linked to its store copy or, for a secret, to the secret the host's process opens
  # at the destination below the link `secrets`. The link names its source as stated, so a secret's
  # link follows each swap of `secrets`.
  homes =
    { config, ... }:
    let
      files = host.files ++ host.process.files;
      owners = lib.subtractLists host.process.users (lib.unique (map (file: file.owner) files));
      link =
        file:
        if file ? source then
          source file.source
        else
          "${config.services.belmont.secrets}${file.destination}";
      below =
        home: file:
        if lib.hasPrefix "${home}/" file.destination then
          lib.removePrefix "${home}/" file.destination
        else
          throw "`${file.destination}` lies outside its owner's home, `${home}`; a module places a file elsewhere, as `environment.etc` does";
    in
    {
      hjem.users = lib.genAttrs host.process.users (
        user:
        { config, ... }:
        {
          files = lib.listToAttrs (
            map (
              file:
              lib.nameValuePair (below config.directory file) {
                source = link file;
                followSymlinks = false;
              }
            ) (lib.filter (file: file.owner == user) files)
          );
        }
      );
      assertions = [
        {
          assertion = owners == [ ];
          message = "infra manages files of ${lib.concatStringsSep ", " owners}, which the host does not carry";
        }
      ];
    };

  classes = {
    nixos = import "${nixpkgs}/nixos/lib/eval-config.nix" {
      system = null;
      specialArgs = { inherit inputs; };
      modules = [
        ./nixos/boot.nix
        ./nixos/filesystem.nix
        ./nixos/image.nix
        ./nixos/belmont.nix
        self.inputs.hjem.nixosModules.default
        options
        homes
        {
          # A guest mounts each share of its hypervisor at the share's path on the hypervisor. A
          # share the hypervisor does not offer leaves its path empty and the boot unaffected.
          fileSystems = lib.listToAttrs (
            map (
              share:
              lib.nameValuePair share.path {
                device = share.tag;
                fsType = "virtiofs";
                options = [ "nofail" ];
              }
            ) (lib.optionals (host ? hypervisor) (shares host.hypervisor.users host.shares))
          );

          # The kernel takes the name from systemd-sysctl, which a switch restarts when its
          # configuration changes, so a host converged from the base system runs under its name.
          boot.kernel.sysctl."kernel.hostname" = lib.mkIf (name != null) name;
          system.stateVersion = host.state-version;
          users.users = lib.genAttrs host.process.users (_: {
            isNormalUser = true;
          });
          boot.binfmt.emulatedSystems = host.emulated-systems;
          services.belmont = {
            inherit (host) process;
          };
        }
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
          ./darwin/belmont.nix
          self.inputs.hjem.darwinModules.default
          options
          homes
          {
            # What nix-darwin's flake states of a system it evaluates from pinned sources.
            nixpkgs.source = nixpkgs;
            system.checks.verifyNixPath = lib.mkDefault false;
            system.darwinRevision = lib.mkIf (nix-darwin ? rev) nix-darwin.rev;
            users.users = lib.genAttrs host.process.users (user: {
              home = "/Users/${user}";
            });
            services.belmont = {
              inherit (host) process guests;
            };
          }
        ]
        ++ map module host.modules;
      };
  };
in
classes.${class}
