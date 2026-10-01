# lib.compose: a host's NixOS system from its document and infra's tree.
#
# The document is build::Document, resolved by Rust: each field sets its NixOS option as given.
# The system builds from the document's nixpkgs pin, with belmont's packages from the same package
# set. Infra is read one file at a time, so the system changes only with the files its document
# names, and its inputs are the document and the two trees' contents.
{ self }:
document: infra:
let
  nixpkgs = builtins.fetchTree document.nixpkgs;
  lib = import "${nixpkgs}/lib";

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

  # The files placed from infra as they are; the daemon places each sealed copy.
  placed = builtins.filter (file: file ? source) document.files;

  # The document's fields as NixOS options.
  options =
    { pkgs, ... }:
    {
      nixpkgs.hostPlatform = document.system;
      nixpkgs.overlays = [ self.overlays.default ];
      networking.hostName = lib.mkIf (document.host != null) document.host;
      users.users = lib.genAttrs document.users (_: {
        isNormalUser = true;
      });
      environment.systemPackages = map (name: pkgs.${name}) document.packages;
      # Each directory on the way to a file, owned as the file is, then the file, linked into the
      # store. One directory stated twice must state one mode and owner.
      systemd.tmpfiles.settings.belmont = lib.mkMerge (
        map (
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
          // {
            ${file.destination}."L+".argument = "${source file.source}";
          }
        ) placed
      );
      # The whole document, which the system's services read: the topology, the roles and the
      # sealed copies.
      environment.etc."belmont/document.json".text = builtins.toJSON document;
    };
in
import "${nixpkgs}/nixos/lib/eval-config.nix" {
  system = null;
  modules = [
    ./boot.nix
    ./filesystem.nix
    ./image.nix
    options
  ]
  ++ map module document.modules;
}
