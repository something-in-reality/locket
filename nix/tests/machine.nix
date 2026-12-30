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
  # By this directory the driver copies files.
  fileSystems."/tmp/shared" = {
    device = "shared";
    fsType = "virtiofs";
  };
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
  # `nix` evaluates and builds nothing: it prints what the flake check has evaluated, and everything is built.
  environment.systemPackages = [
    pkgs.git
    (lib.hiPrio (
      pkgs.writeShellScriptBin "nix" ''
        case "$*" in
          "eval --json .#"*) exec cat ~/evaluated/"''${3#.#}" ;;
          # The default package of the flake.
          "run . -- "*) shift 3; exec ~/evaluated/default "$@" ;;
          # Without arguments, it would build the default package.
          "build --no-link "*) ;;
          *) echo "error: nix $*" >&2; exit 1 ;;
        esac
      ''
    ))
  ];
  system.stateVersion = lib.mkDefault "27.05";
}
