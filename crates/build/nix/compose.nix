# lib.compose: a host's NixOS system from its input and infra's tree.
#
# The input is build's host input, read with builtins.fromTOML. Its name is the hostname, absent
# for the generic system; its platform is nixpkgs.hostPlatform; its nixpkgs pin is the package set
# the system builds from, with belmont's packages from the same set; its state-version is
# system.stateVersion; its modules are imported from infra; its packages are installed; its users
# become normal users; its files become tmpfiles rules; and its access table, on the log role's
# host, is services.belmont-log's input. TOML has no null, so an omitted field reads as
# `host.<field> or null`. Infra is read one file at a time, so the system changes only with the
# files its input names.
{ self }:
host: infra:
let
  nixpkgs = builtins.fetchTree host.nixpkgs;
  lib = import "${nixpkgs}/lib";
  name = host.name or null;

  # One file or directory of infra, alone in the store. The name is constant, since a store name
  # refuses the leading period a placed file's name may carry.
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

  # A placed file's tmpfiles rules: a `d` rule for each directory on the way to it, owned as the
  # file is, and for a file placed as infra holds it, an `L+` rule linking it to its store copy.
  # The daemon writes each sealed copy into its directory. One directory stated by two files must
  # state one mode and owner.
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
    };

  # The input's fields as NixOS options.
  options =
    { pkgs, ... }:
    {
      nixpkgs.hostPlatform = host.platform;
      nixpkgs.overlays = [ self.overlays.default ];
      networking.hostName = lib.mkIf (name != null) name;
      system.stateVersion = host.state-version;
      users.users = lib.genAttrs host.users (_: {
        isNormalUser = true;
      });
      environment.systemPackages = map (
        package:
        pkgs.${package} or (throw "infra selects the package `${package}`, which nixpkgs does not define")
      ) host.packages;
      systemd.tmpfiles.settings.belmont = lib.mkMerge (map rules host.files);
      services.belmont-log = {
        enable = host ? access;
        input = host.access or { };
      };
    };
in
import "${nixpkgs}/nixos/lib/eval-config.nix" {
  system = null;
  modules = [
    ./boot.nix
    ./filesystem.nix
    ./image.nix
    self.nixosModules.belmont-log
    options
  ]
  ++ map module host.modules;
}
