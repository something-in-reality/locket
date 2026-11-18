# lib.compose: a host's NixOS system from its configuration and infra's tree.
#
# The configuration is build's, read with builtins.fromTOML. Its name is the hostname, absent for
# the base system; its platform is nixpkgs.hostPlatform; its nixpkgs pin is the package set the
# system builds from; its state-version is system.stateVersion; its modules are imported from
# infra; its packages are installed; its users become normal users; its managed files become
# tmpfiles rules; a builder's emulated systems run under binfmt; and the whole configuration is
# services.belmont's, the host's process. belmont's own packages are this flake's, so every
# closure holds the belmont-nixos of the belmont that evaluated it. TOML has no null, so an
# omitted field reads as `host.<field> or <default>`.
# Infra is read one file at a time, so the system changes only with the files its configuration
# names.
{ self }:
host: infra:
let
  nixpkgs = builtins.fetchTree host.nixpkgs;
  lib = import "${nixpkgs}/lib";
  name = host.name or null;
  roles = host.roles or { };

  # One file or directory of infra, alone in the store. The name is constant, since a store name
  # refuses the leading period a managed file's name may carry.
  source =
    path:
    builtins.path {
      path = "${infra}/${path}";
      name = "source";
    };

  # The module at `path` of infra. A fragment holds two modules, `system` for every OS and `nixos`
  # for NixOS hosts, and both are imported; any other key is refused by name.
  module =
    path:
    let
      fragment = import (source path);
      others = lib.subtractLists [ "system" "nixos" ] (lib.attrNames fragment);
    in
    if others != [ ] then
      throw "infra's `${path}` states ${lib.concatStringsSep ", " others} beside its modules `system` and `nixos`"
    else
      {
        _file = path;
        imports = [
          (fragment.system or { })
          (fragment.nixos or { })
        ];
      };

  # A managed file's tmpfiles rules: a `d` rule for each directory on the way to it, owned as the
  # file is, and an `L+` rule linking it to its store copy, or for a secret, to the secret the
  # host's process opens at the destination below the link /run/belmont-secrets. One directory
  # stated by two files must state one mode and owner.
  rules =
    file:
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
      ${file.destination}."L+".argument = "/run/belmont-secrets${file.destination}";
    };

  # The configuration's fields as NixOS options.
  options =
    { pkgs, ... }:
    {
      nixpkgs.hostPlatform = host.platform;
      nixpkgs.overlays = [ self.overlays.default ];
      networking.hostName = lib.mkIf (name != null) name;
      # The kernel takes the name from systemd-sysctl, which a switch restarts when its
      # configuration changes, so a host converged from the base system runs under its name.
      boot.kernel.sysctl."kernel.hostname" = lib.mkIf (name != null) name;
      system.stateVersion = host.state-version;
      system.extraDependencies = [ self.outPath ];
      users.users = lib.listToAttrs (
        map (user: lib.nameValuePair user { isNormalUser = true; }) host.users
      );
      environment.systemPackages = map (
        package:
        pkgs.${package} or (throw "infra names the package `${package}`, which nixpkgs does not define")
      ) host.packages;
      systemd.tmpfiles.settings.belmont = lib.mkMerge (map rules host.files);
      boot.binfmt.emulatedSystems = roles.builder.emulated-systems or [ ];
      services.belmont = {
        enable = true;
        configuration = host;
      };
    };
in
import "${nixpkgs}/nixos/lib/eval-config.nix" {
  system = null;
  modules = [
    ./nixos/boot.nix
    ./nixos/filesystem.nix
    ./nixos/image.nix
    ./nixos/belmont.nix
    options
  ]
  ++ map module host.modules;
}
