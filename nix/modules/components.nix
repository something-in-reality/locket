# `locket.components`: what a host runs under its kernel, a component by its name, as `systemd.services` has
# its services. That of an app or of a provider of accounts is set by what its flake says of it
# (`nix/locket.nix`), and each other of locket's own by the `component.nix` beside its world. What a component
# may do is what its world imports. The host's system has each as a file, /etc/locket/components/<name>.json,
# which the kernel reads as it starts and as it is reloaded.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.locket;
  inherit (lib) mkOption types;
  inherit (import ../options/types.nix lib) hostname size;
  # The interfaces that a world imports and exports, or the file that says them.
  world = lib.mkOptionType {
    name = "world";
    description = "path of a `world.wit`, or the `imports` and `exports` of one";
    check =
      value:
      types.pathInStore.check value
      ||
        lib.isAttrs value
        &&
          lib.attrNames value == [
            "exports"
            "imports"
          ]
        && lib.all (types.listOf types.str).check (lib.attrValues value)
        && lib.all lib.isString (lib.concatLists (lib.attrValues value));
    merge =
      loc: definitions:
      let
        value = lib.mergeEqualOption loc definitions;
      in
      if lib.isAttrs value then value else import ../world.nix lib value;
  };

  component =
    { config, name, ... }:
    {
      options = {
        world = mkOption {
          type = world;
          example = lib.literalExpression "./world.wit";
          description = "The component's `world.wit`, or what it says: its `imports` and its `exports`, each a list of interfaces with their versions. The interfaces that its world imports are all that the component may call, and those that it exports answer other components.";
        };

        package = mkOption {
          type = types.pathInStore;
          default = "${cfg.package.components}/${name}";
          defaultText = lib.literalMD "the component of its name in locket's release";
          description = "The package whose `component.wasm` the component is.";
        };

        hostnames = mkOption {
          type = types.listOf hostname;
          default = [ ];
          example = [ "example.org" ];
          description = "The hostnames that the component serves, as it exports `wasi:http/handler`.";
        };

        memory = mkOption {
          type = size;
          default = "64 MiB";
          description = "The most memory that the component may use, in bytes or as a size such as `64 MiB`.";
        };

        settings = mkOption {
          type = types.attrsOf types.str;
          default = { };
          example.greeting = "hello";
          description = "The component's settings, which are its environment.";
        };

        topics = mkOption {
          type = types.attrsOf types.str;
          default = { };
          example."notes.note.v1" = "30 days";
          description = "The topics that the component reads and writes in the database, each with how long it keeps an event: `forever`, or a period such as `30 days`. The newest event of each key always stays, and `0s` keeps no other. A topic is of one component, but one of locket's own, `locket.…`, of each that has it.";
        };

        secrets = mkOption {
          type = types.attrsOf types.path;
          default = { };
          example.api-key = lib.literalExpression "./api-key.secret";
          description = "The secrets that the component opens through `locket:key/open`, by the name that it has for each: a sealed file of the locket's directory. An app's flake sets none, as a secret is of who wrote the locket's files (`apps.<app>.secrets`).";
        };

        # Its file, which a build of it checks by loading the component.
        file = mkOption {
          type = types.package;
          internal = true;
          readOnly = true;
          default = pkgs.writeTextFile {
            name = "${name}.json";
            text = builtins.toJSON {
              inherit (config) memory settings world;
              package = "${config.package}";
            };
            checkPhase = ''
              ${lib.getExe' cfg.package "locketd"} check "$target"
            '';
          };
        };

        # Whether the component makes the DNS records of the locket's names in its accounts, which are zones.
        zones = mkOption {
          type = types.bool;
          internal = true;
          default = false;
        };
      };
    };
in
{
  options.locket.components = mkOption {
    type = types.attrsWith {
      placeholder = "component";
      elemType = types.submodule component;
    };
    default = { };
    description = "The components that the host runs, by name.";
  };

  config = lib.mkIf cfg.enable {
    environment.etc = lib.mapAttrs' (
      name: component: lib.nameValuePair "locket/components/${name}.json" { source = component.file; }
    ) config.locket.components;
  };
}
