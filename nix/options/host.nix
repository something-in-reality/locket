# A host of the locket, `hosts.<host>`. Exactly one of `platform` and the providers' options says what its
# machine is.
{ lib, platforms, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) module providers user;
in
{
  options = {
    platform = mkOption {
      type = types.nullOr (types.enum platforms);
      default = null;
      example = "aarch64-darwin";
      description = "The nix system of a machine that a person installs.";
    };

    modules = mkOption {
      type = types.listOf module;
      default = [ ];
      example = lib.literalExpression "[ ./modules/base ./modules/music.nix inputs.disko.nixosModules.default ]";
      description = "The modules of the host's system: a file, a folder of one module, or a folder of modules, which is each module in it; or a module of another flake.";
    };

    users = mkOption {
      type = types.listOf user;
      example = [ "user" ];
      description = "The host's users: the locket's `users`, unless the host lists its own. A user's configuration of their own, if they have one, is the module `users/<user>/`. A host with none has nobody who acts from it.";
    };
  }
  // lib.mapAttrs (
    provider: options:
    mkOption {
      type = types.nullOr (types.submodule options);
      default = null;
      description = "A machine that `${provider}` makes.";
    }
  ) (providers "machine");
}
