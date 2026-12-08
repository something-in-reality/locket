# The evaluation of a locket: the two functions `deploy` applies through `nix eval`.
#
# A WebAssembly component is provided by a flake: the input of the locket's flake that
# `locket.toml` names as its `source`, or locket's own flake for a component of its release. The
# flake that provides the component `<name>` exposes
#
#   components.<name>              the directory in the store that holds its `world.wit`, its
#                                  `deps/` and its `component.toml`
#   packages.<platform>.<name>     the derivation whose output holds its `component.wasm`
#
# `components` takes
#
#   { <component> = { source; }; }
#
# each component by the input that provides it, `null` for one of locket's release, and returns
#
#   { <component> = <directory>; }
#
# `derivations` takes
#
#   {
#     hosts.<host> = { platform; modules; listen; };
#     components.<component> = { source; platform; };
#   }
#
# each host locket switches, by its platform, the names of its modules and the TCP ports its
# components' grants listen on; and each component, by the input that provides it and the platform
# it is built on. It returns
#
#   {
#     hosts.<host> = { system; requirements; };
#     components.<component> = <derivation>;
#   }
#
# each host's system, the store path of its toplevel's derivation, and what it requires of the
# accounts (requires.nix); and the store path of each component's derivation.
#
# A host's system is nixpkgs' `nixosSystem` or nix-darwin's `darwinSystem`, by its platform's
# class, of locket's module of the class, `nixosModules.default` or `darwinModules.default`;
# requires.nix; its name, its platform and, on NixOS, its listening ports as firewall rules; and the
# parts of its modules. Every module takes `inputs`, the locket's flake's inputs.
{ self, inputs }:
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

  # The flake that provides the component `name`: the input `source` of the locket's flake, or
  # locket's own where `source` is null.
  provides =
    name: source:
    if source == null then
      self
    else
      inputs.${source} or (throw "no input `${source}` in the locket's flake: the source of `${name}`");

  # The directory of the component `name`, in the store.
  directory =
    name: stated:
    let
      flake = provides name stated.source;
    in
    "${
      flake.components.${name}
        or (throw "the flake that provides `${name}` has no `components.${name}`")
    }";

  # The store path of the derivation of the component `name`, built on its platform.
  derivation =
    name: stated:
    let
      flake = provides name stated.source;
    in
    (flake.packages.${stated.platform}.${name}
      or (throw "the flake that provides `${name}` has no `packages.${stated.platform}.${name}`")
    ).drvPath;
in
{
  components = lib.mapAttrs directory;

  derivations =
    { hosts, components }:
    {
      hosts = lib.mapAttrs host hosts;
      components = lib.mapAttrs derivation components;
    };
}
