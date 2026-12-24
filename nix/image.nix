# The base image of the Linux platform `system`, which lib.outputs states as a locket's
# `packages.<system>.image`: NixOS of the locket's nixpkgs, the profile `host` with the kernel
# enabled and no credential, generic to every host of its platform, as the disk of
# modules/image.nix. It boots and runs `locketd`, which takes systemd's credential `locket`
# (nixos.nix) and waits for its declaration.
{ self }:
system:
(self.inputs.nixpkgs.lib.nixosSystem {
  modules = [
    self.nixosModules.host
    ./modules/image.nix
    (
      { lib, ... }:
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = lib.trivial.release;
        services.locket.enable = true;
        # The locket's builder is a host too, whose first system nothing else builds. It runs there alone.
        locket.components.builder.world = ../system/builder/world.wit;
      }
    )
  ];
}).config.system.build.image
