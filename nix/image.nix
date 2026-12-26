# The system with which a machine of Google Cloud starts. `system.build.image` is an archive of `disk.raw`, as Google Cloud
# imports it.
{ self, pkgs }:
let
  inherit (self.inputs.nixpkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
in
lib.nixosSystem {
  modules = [
    (import ./host.nix {
      package = self.packages.${platform}.default;
      secrets = { };
      public = false;
    })
    ./google-cloud.nix
    (
      { config, pkgs, ... }:
      {
        nixpkgs.hostPlatform = platform;
        system.stateVersion = config.system.nixos.release;
        # It has no other system to return to, and waits for its credential.
        boot.loader.systemd-boot = {
          enable = true;
          bootCounting.enable = lib.mkForce false;
        };
        system.build.image = import "${self.inputs.nixpkgs}/nixos/lib/make-disk-image.nix" {
          inherit config lib pkgs;
          name = "locket-google-cloud";
          format = "raw";
          partitionTableType = "efi";
          bootSize = "1G";
          copyChannel = false;
          postVM = ''
            mv $diskImage disk.raw
            # Google Cloud takes whole GiB.
            truncate --size=%1G disk.raw
            tar --format=oldgnu -Szcf $out/locket.tar.gz disk.raw
            rm disk.raw
          '';
        };
      }
    )
  ];
}
