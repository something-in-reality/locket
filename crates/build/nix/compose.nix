# lib.compose: a host's NixOS system from its document and infra's tree.
#
# The document is build::Document, resolved by Rust: each field routes onto NixOS as it is given.
# The system builds from the document's nixpkgs pin, with belmont's packages from the same package
# set. Infra is read one file at a time, so the system changes only with the files its document
# names, and no revision metadata is read.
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

  # The module at `path` of infra. A fragment states its class halves, `system.` for every OS and
  # `nixos.` for Linux, and both are imported; any other key is refused by name.
  module =
    path:
    let
      fragment = import (source path);
      unclassed = lib.subtractLists [ "system" "nixos" ] (lib.attrNames fragment);
    in
    if unclassed != [ ] then
      throw "infra's `${path}` states ${lib.concatStringsSep ", " unclassed} beside its class halves `system` and `nixos`"
    else
      {
        imports = [
          (fragment.system or { })
          (fragment.nixos or { })
        ];
      };

  # The files placed from infra as they are; a sealed file is the daemon's to open.
  placed = builtins.filter (file: file ? source) document.files;

  # The document's fields, routed onto NixOS.
  routed =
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
      # store.
      systemd.tmpfiles.rules =
        lib.unique (
          lib.concatMap (
            file: map (dir: "d ${dir.path} ${dir.mode} ${file.owner} ${file.group} -") file.directories
          ) placed
        )
        ++ map (file: "L+ ${file.destination} - - - - ${source file.source}") placed;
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
    routed
  ]
  ++ map module document.modules;
}
