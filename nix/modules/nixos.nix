# A NixOS host's kernel: `locket kernel`, the host's one locket process, a systemd service started
# at boot and restarted whenever it exits, on the disk disk.nix lays out. Its state directory holds
# the components granted `state`; its cache directory holds the newest declaration and the
# components it loaded, which a host starts from without the log. Both persist.
#
# It runs as root: the `nixos` component switches the host's system through `proc`.
#
# locket-credential.service places the host's credential at /boot/locket.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
{
  imports = [ (import ./disk.nix { inherit self; }) ];

  systemd.services.locket = {
    description = "locket kernel";
    wantedBy = [ "multi-user.target" ];
    # It starts once the network is online, so its first connection has an address and a route.
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    # A switch that changes the unit restarts it in place.
    stopIfChanged = false;
    # nix, which `proc` runs by name.
    path = [ config.nix.package ];
    startLimitIntervalSec = 0;
    serviceConfig = {
      ExecStart = lib.concatStringsSep " " [
        (lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.kernel)
        "kernel"
        "--credential %d/locket"
        "--state %S/locket"
        "--cache %C/locket"
      ];
      LoadCredential = "locket:/boot/locket";
      StateDirectory = "locket";
      StateDirectoryMode = "0700";
      CacheDirectory = "locket";
      CacheDirectoryMode = "0700";
      # The files `log` and `blob` hold open are the kernel's; this is systemd's own hard limit.
      LimitNOFILE = 524288;
      # Its diagnostics reach the machine's console beside the journal, where a host that never
      # receives its declaration is read.
      StandardOutput = "journal+console";
      StandardError = "journal+console";
      Restart = "always";
      RestartSec = "5s";
    };
  };

  environment.persistence."/pool".directories = [
    "/var/lib/locket"
    "/var/cache/locket"
  ];

  # The host's credential where the disk it booted carries none at /boot/locket: taken from the
  # file `locket` of the FAT volume labelled `locket`, a second disk of a Compute Engine instance
  # or a USB stick on a machine of its own, written to /boot/locket, and overwritten and removed
  # from the volume. It waits for the volume only while /boot/locket is absent; at every boot it
  # removes from a volume present the copy of the credential /boot/locket holds, which a boot that
  # ended between the two steps left there.
  systemd.services.locket-credential = {
    description = "locket's credential from the volume labelled locket";
    wantedBy = [ "locket.service" ];
    before = [ "locket.service" ];
    requires = [ "boot.mount" ];
    after = [ "boot.mount" ];
    restartIfChanged = false;
    path = [
      config.systemd.package
      pkgs.util-linux
      pkgs.coreutils
      pkgs.diffutils
    ];
    serviceConfig = {
      Type = "oneshot";
      PrivateTmp = true;
    };
    script = ''
      volume=/dev/disk/by-label/locket
      if [ ! -e /boot/locket ]; then
        udevadm wait --timeout=120 "$volume"
      elif [ ! -e "$volume" ]; then
        exit 0
      fi
      mkdir /tmp/volume
      mount -t vfat -o umask=0077 "$volume" /tmp/volume
      if [ ! -e /boot/locket ]; then
        cp /tmp/volume/locket /boot/locket.new
        sync /boot/locket.new
        mv /boot/locket.new /boot/locket
        sync /boot
      fi
      if cmp -s /tmp/volume/locket /boot/locket; then
        shred --remove /tmp/volume/locket
      fi
      umount /tmp/volume
    '';
  };
}
