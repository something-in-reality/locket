# lib.compose: a host's system from `configuration`, which build renders as TOML, the declaration
# tree `infrastructure`, the locket's locked flake `inputs`, and the locket's `systems` by host
# name, through nixpkgs' `lib.nixosSystem` or nix-darwin's `lib.darwinSystem` by the
# configuration's class. A darwin host reads of its guests' systems the devices each states; a
# guest's system reads nothing of its hypervisor's; the gateway's host reads every host's
# `locket.listeners`, and every NixOS host whether another holds the gateway; so the systems
# refer to each other without a cycle. lib.outputs calls it for each host of a locket's flake.
#
# What a module reads outside a host's whole system, as `locket.requirements` is read, fails by
# `throw`; what matters to the toplevel alone fails by an assertion.
{ self }:
{
  configuration,
  infrastructure,
  inputs,
  systems,
}:
let
  inherit (inputs.nixpkgs) lib;
  inherit (configuration) class;

  # The configuration with each guest of a darwin host given the devices its own system states,
  # `locket.<device>` of each of devices.nix's.
  devices = lib.attrNames (import ./modules/devices.nix lib);
  host =
    configuration
    // lib.optionalAttrs (configuration ? guests) {
      guests = map (
        guest: guest // lib.getAttrs devices systems.${guest.name}.config.locket
      ) configuration.guests;
    };

  # One part of infrastructure, a `.nix` file or a directory, or one managed file, alone in the
  # store, so the system changes only with the files its configuration names; less a part's
  # `home/` tree, whose files are managed files with store copies of their own, and its
  # `secrets/`, which reach the system rekeyed through its process. The name is constant, since a
  # store name refuses the leading period a managed file's name may carry.
  source =
    path:
    let
      root = "${infrastructure}/${path}";
    in
    builtins.path {
      path = root;
      name = "source";
      filter =
        below: type:
        !(
          type == "directory"
          && lib.elem below [
            "${root}/home"
            "${root}/secrets"
          ]
        );
    };

  # The part at `path` of the declaration, one of the configuration's `modules`, which
  # `declaration` lists: each part of the modules a host takes, and each user's folder, one part.
  # A part is `{ inputs?; nixos?; darwin?; }`: the module for NixOS hosts, the module for darwin
  # hosts, and its `inputs`, which locket writes into the locket's flake and each module receives
  # as `inputs`. The host's class imports its own; any other key is refused by name.
  module =
    path:
    let
      file = import (source path);
      others = lib.subtractLists [ "nixos" "darwin" "inputs" ] (lib.attrNames file);
    in
    if others != [ ] then
      throw "unknown attributes in `${path}`: ${lib.concatStringsSep ", " others}\nhelp: use `inputs`, `nixos` or `darwin`"
    else
      lib.setDefaultModuleLocation path (file.${class} or { });

  # `host`, less its process, which the secrets' module composes, with the value of each field
  # build omits where it is absent: on the base system no name and no membership; on NixOS no
  # hypervisor. options.locket holds no defaults, so this definition is the one definition of
  # each of its options.
  defined = {
    locket = {
      name = null;
      membership = null;
    }
    // lib.optionalAttrs (class == "nixos") {
      hypervisor = null;
    }
    // removeAttrs host [ "process" ];
  };

  # What the modules of each class take of the composition: locket's flake, the host's
  # configuration and the store copy of each of its parts and files.
  composed = {
    inherit self source;
    configuration = host;
  };

  classes = {
    nixos = lib.nixosSystem {
      specialArgs = { inherit inputs; };
      modules = [
        (import ./modules/nixos (composed // { inherit systems; }))
        defined
      ]
      # A guest runs what the hypervisor's machine expects of it.
      ++ lib.optionals (host ? hypervisor) [
        self.inputs.hypervisor.nixosModules.guest
        ./modules/nixos/guest.nix
      ]
      ++ map module host.modules;
    };

    darwin = inputs.nix-darwin.lib.darwinSystem {
      specialArgs = { inherit inputs; };
      modules = [
        (import ./modules/darwin composed)
        defined
      ]
      ++ map module host.modules;
    };
  };
in
classes.${class}
