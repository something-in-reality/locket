# The evaluation of a locket: the function `deploy` applies through `nix eval` to
#
#   {
#     hosts.<host> = { platform; modules; listen; };
#     components.<component> = { source; platform; };
#   }
#
# each host locket switches, by its platform, the names of its modules and the TCP ports its
# components' grants listen on; and each component with a source, by the input of the locket's
# flake that builds it and the platform it is built on. It returns
#
#   {
#     hosts.<host> = { system; requirements; };
#     components.<component> = { derivation; world; };
#   }
#
# each host's system, the store path of its toplevel's derivation, and what it requires of the
# accounts (requires.nix); and each component's derivation, its source's
# `packages.<platform>.default`, and its world, the text of the source's `world.wit`.
#
# A host's system is nixpkgs' `nixosSystem` or nix-darwin's `darwinSystem`, by its platform's
# class, of locket's module of the class, `nixosModules.default` or `darwinModules.default`;
# requires.nix; its name, its platform and, on NixOS, its listening ports as firewall rules; and the
# parts of its modules. Every module takes `inputs`, the locket's flake's inputs.
{ self, inputs }:
{ hosts, components }:
let
  inherit (self.inputs.nixpkgs) lib;

  # The class of the systems of `platform`.
  classOf = platform: if lib.hasSuffix "-darwin" platform then "darwin" else "nixos";

  # The module of `class` of the part at `path`, `relative` in the locket's directory. The part is
  # copied to the store alone, so a system changes only with the parts it takes. A part is
  # `{ nixos?; darwin?; }`, its module of each class; one that states none of `class` gives none.
  part =
    class: relative: path:
    let
      stated = import (
        builtins.path {
          inherit path;
          name = "source";
        }
      );
      others = lib.subtractLists [ "nixos" "darwin" ] (lib.attrNames stated);
    in
    if others != [ ] then
      throw "unknown attributes ${
        lib.concatMapStringsSep ", " (other: "`${other}`") others
      } in `${relative}`: expected `nixos` or `darwin`"
    else
      lib.setDefaultModuleLocation relative (stated.${class} or { });

  # The modules of `class` of the parts of the module `module`, the directory `modules/<module>/`:
  # each `<part>.nix`, and each `<part>/` that holds `default.nix`.
  parts =
    class: module:
    let
      directory = "${inputs.self}/modules/${module}";
      isPart =
        name: type:
        (type == "regular" && lib.hasSuffix ".nix" name)
        || (type == "directory" && builtins.pathExists "${directory}/${name}/default.nix");
      found = lib.filterAttrs isPart (builtins.readDir directory);
    in
    if builtins.pathExists directory then
      lib.mapAttrsToList (name: _: part class "modules/${module}/${name}" "${directory}/${name}") found
    else
      throw "no module `${module}`: expected the directory `modules/${module}`";

  host =
    name: stated:
    let
      class = classOf stated.platform;
      compose =
        {
          nixos = self.inputs.nixpkgs.lib.nixosSystem;
          darwin = self.inputs.nix-darwin.lib.darwinSystem;
        }
        .${class};
      module =
        {
          nixos = self.nixosModules.default;
          darwin = self.darwinModules.default;
        }
        .${class};
      system = compose {
        specialArgs = { inherit inputs; };
        modules = [
          module
          ./requires.nix
          {
            nixpkgs.hostPlatform = stated.platform;
            networking.hostName = name;
          }
        ]
        ++ lib.optional (class == "nixos") { networking.firewall.allowedTCPPorts = stated.listen; }
        ++ lib.concatMap (parts class) stated.modules;
      };
    in
    {
      system = system.config.system.build.toplevel.drvPath;
      inherit (system.config.locket) requirements;
    };

  component =
    name: stated:
    let
      source =
        inputs.${stated.source}
          or (throw "no input `${stated.source}` in the locket's flake: the source of `${name}`");
    in
    {
      derivation = source.packages.${stated.platform}.default.drvPath;
      world = builtins.readFile "${source}/world.wit";
    };
in
{
  hosts = lib.mapAttrs host hosts;
  components = lib.mapAttrs component components;
}
