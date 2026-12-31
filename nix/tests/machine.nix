# What a machine of a test has beside its system: the shell of the test's driver, virtual hardware, and the programs of a user.
{
  lib,
  modulesPath,
  pkgs,
  ...
}:
{
  imports = [
    "${modulesPath}/testing/test-instrumentation.nix"
    "${modulesPath}/profiles/minimal.nix"
  ];
  boot = {
    initrd.availableKernelModules = [
      "virtio_pci"
      "virtio_blk"
      "virtio_console"
    ];
    loader.systemd-boot.enable = true;
    loader.timeout = 0;
    loader.efi.canTouchEfiVariables = false;
  };
  # The hosts find each other by mDNS.
  networking.firewall.enable = false;
  # Without the source of nixpkgs, a machine copies less.
  nixpkgs.flake.source = lib.mkForce null;
  system.disableInstallerTools = true;
  # The cache of the test does not sign.
  nix.settings.require-sigs = false;
  environment.systemPackages = [
    pkgs.git
    pkgs.tcpdump
  ];
  system.stateVersion = lib.mkDefault "27.05";
}
