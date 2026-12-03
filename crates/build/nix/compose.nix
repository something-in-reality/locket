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

  # Each part's store copy, and its module of the host's class, as parts.nix reads them: each part
  # of the modules a host takes, and each user's folder, one part.
  parts = import ./parts.nix { inherit lib infrastructure; };
  inherit (parts) source;
  module = parts.module class;

  # `host`, less its process, which the secrets' module composes, with the value of each field
  # build omits where it is absent: on the base system no name and no membership; no apps; on
  # NixOS no hypervisor. options.locket holds no defaults, so this definition is the one
  # definition of each of its options.
  defined = {
    locket = {
      name = null;
      membership = null;
      apps = { };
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
