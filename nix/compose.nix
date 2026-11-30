# lib.compose: a host's system from its configuration, infra's tree and the cluster's inputs.
#
# The configuration is build's, read with builtins.fromTOML. The inputs are the cluster's flake's,
# locked: `nixpkgs`, `nix-darwin` when the cluster has a darwin host, `belmont`, and each input a
# fragment states. Its platform is nixpkgs.hostPlatform and decides the host's class, the module
# system's name for the modules a system evaluates: a Linux platform composes a NixOS system
# through nixpkgs' eval-config.nix, and a Darwin platform a darwin system through nix-darwin's. For
# both classes its name is the hostname; `nixpkgs` is the package set the system builds from; and
# its modules are imported from infra, each given `inputs`, as `lock` lists them: hosts/default,
# hosts/<class>, hosts/<class>/<name>, the bundles the host lists, and its users. belmont's own
# packages are this flake's, and every host carries the belmont that evaluated it. Its `process`
# table is services.belmont's, what the host's process reads, and each of its managed files, and
# each of the process's files, a secret, is a link to its store copy or to its opened secret.
#
# A NixOS host's name is absent for the base system; its state-version is system.stateVersion; its
# managed files become tmpfiles rules; its emulated systems run under binfmt; the process's users
# become normal users; and a guest mounts the homes its hypervisor shares.
#
# A darwin host's `nix-darwin` is the nix-darwin that evaluates it, as nix-darwin's flake calls
# its eval-config.nix; its process's users are accounts of the Mac with their homes below /Users;
# its managed files are placed by nix-darwin's activation; and its guests run under
# services.belmont. Its system.stateVersion is infra's.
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
      networking.hostName = lib.mkIf (name != null) name;
      environment.systemPackages = [ pkgs.belmont ];
    };

  # What a managed file's destination links to: its store copy, or for a secret, the secret the
  # host's process opens at the destination below the link `secrets`.
  target =
    secrets: file: if file ? source then "${source file.source}" else "${secrets}${file.destination}";

  # A managed file's tmpfiles rules: a `d` rule for each directory on the way to it, owned as the
  # file is, and an `L+` rule linking it to its target. One directory stated by two files must
  # state one mode and owner.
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
    // {
      ${file.destination}."L+".argument = target secrets file;
    };

  # A managed file's activation commands on darwin, where tmpfiles rules have no reader: each
  # directory on the way to it, owned as the file is, then a link to its target in place of
  # whatever file the destination held.
  commands =
    secrets: file:
    lib.concatMapStrings (directory: ''
      install -d -m ${directory.mode} -o ${file.owner} -g ${file.group} ${lib.escapeShellArg directory.path}
    '') file.directories
    + ''
      ln -sfnT ${lib.escapeShellArg (target secrets file)} ${lib.escapeShellArg file.destination}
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
            # A guest mounts each home its hypervisor shares at the home's path on the hypervisor.
            fileSystems = lib.listToAttrs (
              map (
                user:
                lib.nameValuePair "/Users/${user}" {
                  device = user;
                  fsType = "virtiofs";
                }
              ) (host.hypervisor.users or [ ])
            );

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
        inherit (inputs) nix-darwin;
      in
      import "${nix-darwin}/eval-config.nix" {
        inherit lib;
        specialArgs = { inherit inputs; };
        modules = [
          ./darwin/belmont.nix
          options
          (
            { config, ... }:
            {
              # What nix-darwin's flake states of a system it evaluates from pinned sources.
              nixpkgs.source = nixpkgs;
              nixpkgs.flake.source = lib.mkDefault nixpkgs.outPath;
              system.checks.verifyNixPath = lib.mkDefault false;
              system.darwinRevision = lib.mkIf (nix-darwin ? rev) nix-darwin.rev;
              users.users = lib.genAttrs host.process.users (user: {
                home = "/Users/${user}";
              });
              system.activationScripts.postActivation.text =
                lib.concatMapStrings (commands config.services.belmont.secrets)
                  (host.files ++ host.process.files);
              services.belmont = {
                enable = true;
                inherit (host) process guests;
              };
            }
          )
        ]
        ++ map module host.modules;
      };
  };
in
classes.${class}
