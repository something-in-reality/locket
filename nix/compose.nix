# lib.compose: a host's system from its configuration, which build renders as TOML, infrastructure's tree,
# and the cluster's locked flake inputs, through nixpkgs' `lib.nixosSystem` or nix-darwin's
# `lib.darwinSystem` by the configuration's class.
{ self }:
host: infrastructure: inputs:
let
  inherit (inputs.nixpkgs) lib;
  inherit (host) class;

  # One file or directory of infrastructure, alone in the store, so the system changes only with the files
  # its configuration names; less the `home/` trees below a directory, whose files are managed
  # files with store copies of their own, and the `secrets/` trees, whose named secrets the
  # configuration holds rekeyed. The name is constant, since a store name refuses the
  # leading period a managed file's name may carry.
  source =
    path:
    builtins.path {
      path = "${infrastructure}/${path}";
      name = "source";
      filter =
        below: type:
        !(
          type == "directory"
          && lib.elem (baseNameOf below) [
            host.files-directory
            host.secrets-directory
          ]
        );
    };

  # The module at `path` of the declaration, one of the configuration's `modules`, which `declaration`
  # lists: the modules and users a host takes. A
  # `.nix` file is `{ inputs?; nixos?; darwin?; }`: the module for NixOS hosts, the module for
  # darwin hosts, and its `inputs`, which locket writes into the cluster's flake and each module
  # receives as `inputs`. The host's class imports its own; any other key is refused by name.
  module =
    path:
    let
      file = import (source path);
      others = lib.subtractLists [ "nixos" "darwin" "inputs" ] (lib.attrNames file);
    in
    if others != [ ] then
      throw "unknown attributes in `${path}`: ${lib.concatStringsSep ", " others}; expected `inputs`, `nixos` and `darwin`"
    else
      lib.setDefaultModuleLocation path (file.${class} or { });

  # Each of `files` as hjem's, under its owner, one of the host's users, at its path below the
  # owner's home: linked to its store copy or, for a secret, to the secret the host's process
  # opens at `home/<owner>/<path>` below the link `secrets`. The link names its source as stated, so a
  # secret's link follows each swap of `secrets`.
  hjemFiles =
    files:
    { config, ... }:
    let
      inherit (config.locket) users;
      owners = lib.subtractLists users (lib.unique (map (file: file.owner) (files config)));
      link =
        file:
        if file ? source then
          source file.source
        else
          "${config.services.locket.secrets}/home/${file.owner}/${file.path}";
    in
    {
      # A managed file replaces a file already at its path: the declaration states each home's
      # managed files.
      hjem.clobberByDefault = true;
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
          message = "files declared for users ${lib.concatStringsSep ", " owners} missing from the host's `users`";
        }
      ];
    };

  # The configuration the system was composed from, linked from its toplevel as
  # `configuration.json`: `host`; each input of the cluster's flake by its short revision, locket
  # by the version of the package the host carries, and the hypervisor, which locket locks, for
  # a guest and for a host that runs one; and the store path of each module and managed file
  # `host` names, by its path in infrastructure.
  linked =
    { config, ... }:
    let
      revision = _: input: input.shortRev or input.narHash or "";
      paths = host.modules ++ map (file: file.source) (lib.filter (file: file ? source) host.files);
      virtual = host ? hypervisor || (host.guests or [ ]) != [ ];
      configuration = builtins.toFile "configuration.json" (
        builtins.toJSON {
          configuration = host;
          inputs =
            lib.mapAttrs revision inputs
            // {
              locket = config.services.locket.package.version;
            }
            // lib.optionalAttrs virtual {
              hypervisor = revision "hypervisor" self.inputs.hypervisor;
            };
          sources = lib.genAttrs paths (path: "${source path}");
        }
      );
    in
    {
      system.systemBuilderCommands = "ln -s ${configuration} $out/configuration.json";
    };

  # `host` with the value of each field build omits where it is absent: on the base system no name
  # and no membership; on NixOS no ports and no hypervisor. options.locket
  # holds no defaults, so this definition is the one definition of each of its options.
  defined = {
    name = null;
    membership = null;
  }
  // lib.optionalAttrs (class == "nixos") {
    ports = [ ];
    hypervisor = null;
  }
  // host;

  classes = {
    nixos = lib.nixosSystem {
      specialArgs = { inherit inputs; };
      modules = [
        ./nixos/boot.nix
        ./nixos/filesystem.nix
        ./nixos/image.nix
        ./nixos/locket.nix
        self.inputs.hjem.nixosModules.default
        (import ./configuration.nix { inherit self; })
        { locket = defined; }
        (hjemFiles (config: config.locket.files ++ config.locket.process.files))
        linked
        ./nixos/configuration.nix
      ]
      # A guest runs what the hypervisor's machine expects of it.
      ++ lib.optionals (host ? hypervisor) [
        self.inputs.hypervisor.nixosModules.guest
        ./nixos/guest.nix
      ]
      ++ map module host.modules;
    };

    darwin = inputs.nix-darwin.lib.darwinSystem {
      specialArgs = { inherit inputs; };
      modules = [
        (import ./darwin/guests.nix { inherit self; })
        (import ./darwin/locket.nix { inherit self; })
        self.inputs.hjem.darwinModules.default
        (import ./configuration.nix { inherit self; })
        { locket = defined; }
        (hjemFiles (config: config.locket.files ++ config.locket.process.files))
        linked
        ./darwin/configuration.nix
      ]
      ++ map module host.modules;
    };
  };
in
classes.${class}
