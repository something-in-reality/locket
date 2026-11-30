# lib.compose: a host's system from its configuration, infra's tree and the cluster's inputs.
#
# The configuration is build's, read with builtins.fromTOML, and is the value of the option tree
# `belmont`, which configuration.nix and each class's configuration.nix declare. The inputs are the
# cluster's flake's, locked: `nixpkgs`, `nix-darwin` when the cluster has a darwin host, `belmont`,
# and each input a fragment states. The configuration's class picks the module system: `nixos`
# composes through nixpkgs' `lib.nixosSystem`, and `darwin` through nix-darwin's
# `lib.darwinSystem`. `nixpkgs` is the package set the system builds from; its modules are imported
# from infra, each given `inputs`, as `lock` lists them: hosts/default, hosts/<class>,
# hosts/<class>/<name>, the bundles the host lists, and its users. Each managed file is hjem's, at
# its path below its owner's home: a link to its store copy or, on a NixOS host, to its opened
# secret, which hjem's linker places and removes once infra no longer names it.
#
# Every host carries the belmont that evaluated it. A darwin host's system.stateVersion and
# system.primaryUser, which hjem's launchd agent requires, are infra's.
#
# TOML has no null, so the base system's configuration omits its name. Infra is read one file at
# a time, so the system changes only with the files its configuration names.
{ self }:
host: infra: inputs:
let
  inherit (inputs.nixpkgs) lib;
  inherit (host) class;

  # One file or directory of infra, alone in the store, less the `home/` trees below a directory,
  # whose files are managed files with store copies of their own. The name is constant, since a
  # store name refuses the leading period a managed file's name may carry.
  source =
    path:
    builtins.path {
      path = "${infra}/${path}";
      name = "source";
      filter = below: type: !(type == "directory" && baseNameOf below == host.files-directory);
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
      lib.setDefaultModuleLocation path (fragment.${class} or { });

  # Each of `files` as hjem's, under its owner, one of the host's users, at its path below the
  # owner's home: linked to its store copy or, for a secret, to the secret the host's process
  # opens at `<owner>/<path>` below the link `secrets`. The link names its source as stated, so a
  # secret's link follows each swap of `secrets`.
  hjemFiles =
    files:
    { config, ... }:
    let
      inherit (config.belmont) users;
      owners = lib.subtractLists users (lib.unique (map (file: file.owner) (files config)));
      link =
        file:
        if file ? source then
          source file.source
        else
          "${config.services.belmont.secrets}/${file.owner}/${file.path}";
    in
    {
      hjem.users = lib.genAttrs users (user: {
        files = lib.listToAttrs (
          map (
            file:
            lib.nameValuePair file.path {
              source = link file;
              followSymlinks = false;
            }
          ) (lib.filter (file: file.owner == user) (files config))
        );
      });
      assertions = [
        {
          assertion = owners == [ ];
          message = "infra manages files of ${lib.concatStringsSep ", " owners}, which the host does not carry";
        }
      ];
    };

  classes = {
    nixos = lib.nixosSystem {
      specialArgs = { inherit inputs; };
      modules = [
        ./nixos/boot.nix
        ./nixos/filesystem.nix
        ./nixos/image.nix
        ./nixos/belmont.nix
        self.inputs.hjem.nixosModules.default
        (import ./configuration.nix { inherit self; })
        { belmont = host; }
        (hjemFiles (config: config.belmont.files ++ config.belmont.process.files))
        ./nixos/configuration.nix
      ]
      ++ map module host.modules;
    };

    darwin = inputs.nix-darwin.lib.darwinSystem {
      specialArgs = { inherit inputs; };
      modules = [
        ./darwin/guests.nix
        self.inputs.hjem.darwinModules.default
        (import ./configuration.nix { inherit self; })
        { belmont = host; }
        (hjemFiles (config: config.belmont.files))
        ./darwin/configuration.nix
      ]
      ++ map module host.modules;
    };
  };
in
classes.${class}
