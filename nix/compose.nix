# lib.compose: a host's system from its configuration, infra's tree and the cluster's inputs.
#
# The configuration is build's, read with builtins.fromTOML. The inputs are the cluster's flake's,
# locked: `nixpkgs`, `nix-darwin` when the cluster has a darwin host, `belmont`, and each input a
# fragment states. Its platform is nixpkgs.hostPlatform and decides the host's class, the module
# system's name for the modules a system evaluates: a Linux platform composes a NixOS system
# through nixpkgs' eval-config.nix, and a Darwin platform a darwin system through nix-darwin's. For
# both classes its name is the hostname; `nixpkgs` is the package set the system builds from; its
# modules are imported from infra, each given `inputs`, as `lock` lists them: hosts/default,
# hosts/<class>, hosts/<class>/<name>, the bundles the host lists, and its users; and its users are
# normal users with homes. belmont's own packages are this flake's, and every host carries the
# belmont that evaluated it. Each managed file lies in the home of one of the host's users and is
# hjem's: a link to its store copy or, on a NixOS host, to its opened secret, which hjem's linker
# places and removes once infra no longer names it.
#
# A NixOS host's name is absent for the base system; its state-version is system.stateVersion; its
# emulated systems run under binfmt; its `process` table is services.belmont's, what the host's
# process reads, which opens the host's secrets; a guest mounts the shares its hypervisor offers;
# and its closure holds the host process of the belmont that evaluated it.
#
# A darwin host's `nix-darwin` is the nix-darwin that evaluates it, as nix-darwin's flake calls
# its eval-config.nix; its users are accounts of the Mac with their homes below /Users; its guests
# run under services.belmont.guests; and its system carries the belmont that evaluated it, which
# activates the system and writes the host's secrets. Its system.stateVersion and
# system.primaryUser, which hjem's launchd agent requires, are infra's.
#
# TOML has no null, so the base system's configuration omits its name. Infra is read one file at
# a time, so the system changes only with the files its configuration names.
{ self }:
host: infra: inputs:
let
  inherit (inputs) nixpkgs;
  lib = import "${nixpkgs}/lib";
  name = host.name or null;
  class = if (lib.systems.elaborate host.platform).isDarwin then "darwin" else "nixos";

  # The folders a guest mounts from its hypervisor, as the hypervisor's guest daemon offers them.
  shares = import ./shares.nix lib;

  # One file or directory of infra, alone in the store, less the `home/` trees below a directory,
  # whose files are managed files with store copies of their own. The name is constant, since a
  # store name refuses the leading period a managed file's name may carry.
  source =
    path:
    builtins.path {
      path = "${infra}/${path}";
      name = "source";
      filter = below: type: !(type == "directory" && baseNameOf below == "home");
    };

  # The module at `path` of infra. A fragment is `{ inputs?; nixos?; darwin?; }`: the module for
  # NixOS hosts, the module for darwin hosts, and its `inputs`, which belmont writes into the
  # cluster's flake. The host's class imports its own; any other key is refused by name.
  module =
    path:
    let
      fragment = import (source path);
      others = lib.subtractLists [ "nixos" "darwin" "inputs" ] (lib.attrNames fragment);
    in
    if others != [ ] then
      throw "infra's `${path}` states ${lib.concatStringsSep ", " others} beside its modules `nixos` and `darwin` and its `inputs`"
    else
      {
        _file = path;
        imports = [ (fragment.${class} or { }) ];
      };

  # The configuration's fields that are the same options in both classes, and the belmont that
  # evaluated the system, which every host carries.
  options =
    { pkgs, ... }:
    {
      nixpkgs.hostPlatform = host.platform;
      nixpkgs.overlays = [ self.overlays.default ];
      # What lib.nixosSystem and nix-darwin's flake state: the registry and NIX_PATH name the pin.
      nixpkgs.flake.source = lib.mkDefault nixpkgs.outPath;
      networking.hostName = lib.mkIf (name != null) name;
      environment.systemPackages = [ pkgs.belmont ];
    };

  # Each of `files` as hjem's, under its owner, one of the host's users: the path below the
  # owner's home, linked to its store copy or, for a secret, to the secret the host's process opens
  # at the destination below the link `secrets`. The link names its source as stated, so a secret's
  # link follows each swap of `secrets`.
  homes =
    files:
    { config, ... }:
    let
      owners = lib.subtractLists host.users (lib.unique (map (file: file.owner) files));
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
      hjem.users = lib.genAttrs host.users (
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
        (homes (host.files ++ host.process.files))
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
          users.users = lib.genAttrs host.users (_: {
            isNormalUser = lib.mkDefault true;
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
        inherit (inputs) nix-darwin;
      in
      import "${nix-darwin}/eval-config.nix" {
        inherit lib;
        specialArgs = { inherit inputs; };
        modules = [
          ./darwin/guests.nix
          self.inputs.hjem.darwinModules.default
          options
          (homes host.files)
          {
            # What nix-darwin's flake states of a system it evaluates from pinned sources.
            nixpkgs.source = nixpkgs;
            system.checks.verifyNixPath = lib.mkDefault false;
            system.darwinRevision = lib.mkIf (nix-darwin ? rev) nix-darwin.rev;
            users.users = lib.genAttrs host.users (user: {
              home = "/Users/${user}";
            });
            services.belmont.guests = host.guests;
          }
        ]
        ++ map module host.modules;
      };
  };
in
classes.${class}
