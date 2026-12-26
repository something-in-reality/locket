# The host of the test: one disk, one address, and a stand-in for `locketd`.
{

  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  sshKeys = import "${modulesPath}/../tests/ssh-keys.nix" pkgs;

  locketd = pkgs.writeShellApplication {
    name = "locketd";
    runtimeInputs = [ pkgs.iputils ];
    text = ''
      # The secrets in this test are files that name their system.
      if [ "''${1-}" = secrets ]; then
        mkdir -p /run/secrets/machine
        cp "/var/lib/locket/secrets/$(basename "$(readlink -f /run/current-system)")" /run/secrets/machine/token
        exit
      fi
      echo ${sshKeys.snakeOilEd25519PublicKey} > /run/locket/authorized_keys
      until ping -q -c 1 -W 5 10.0.2.2; do sleep 1; done
      touch /run/locket/connected
      while :; do
        # The system of the current configuration, in the place of the log.
        path=$(cat /var/lib/locket/configuration || true)
        if [ "$path" != "''${last-}" ]; then
          last=$path
          basename "$path" > "/var/lib/locket/secrets/$(basename "$path")"
          status=0; locket-switch "$path" || status=$?
          echo "$path $status" > /var/lib/locket/status
        fi
        sleep 1
      done
    '';
  };
in
{
  imports = [
    "${modulesPath}/testing/test-instrumentation.nix"
    "${modulesPath}/profiles/minimal.nix"
  ];

  services.locketd.package = locketd;
  systemd.services.locket-connected.environment.LIMIT = lib.mkForce "90";

  # A service that uses a secret.
  systemd.services.reader = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig.LoadCredential = "token:/run/secrets/machine/token";
    script = "cp $CREDENTIALS_DIRECTORY/token /run/read; exec sleep infinity";
  };

  users.users.alice.isNormalUser = true;
  programs.ssh.extraConfig = "IdentityFile /root/key";
  systemd.tmpfiles.settings.test."/root/key".C = {
    argument = "${sshKeys.snakeOilEd25519PrivateKey}";
    mode = "0600";
  };
  system.switch.inhibitors.test = lib.mkDefault "1";

  networking = {
    useDHCP = false;
    useNetworkd = true;
    firewall.enable = false;
  };
  services.resolved.enable = false;
  systemd.network.wait-online.enable = false;
  systemd.network.networks.ethernet = {
    matchConfig.Name = "eth0";
    address = lib.mkDefault [ "10.0.2.15/24" ];
  };

  fileSystems = {
    "/" = {
      device = "/dev/disk/by-partlabel/root";
      fsType = "ext4";
    };
    "/boot" = {
      device = "/dev/disk/by-partlabel/esp";
      fsType = "vfat";
    };
  };
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
    "virtio_console"
  ];
  boot.loader.timeout = 0;
  boot.loader.efi.canTouchEfiVariables = false;
  system.stateVersion = "27.05";
}
