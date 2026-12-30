# A host that is a machine of Google Cloud, and the image. The metadata of the machine contains the credential of the host.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  esp = config.boot.loader.efi.efiSysMountPoint;
  metadata = "169.254.169.254";
  # Port 53 of the same address is the DNS of the machine.
  rules = pkgs.writeText "metadata.nft" ''
    table inet locket
    delete table inet locket
    table inet locket {
      chain output {
        type filter hook output priority filter;
        ip daddr ${metadata} tcp dport 80 meta skuid != 0 reject
        ip6 daddr fd20:ce::254 tcp dport 80 meta skuid != 0 reject
      }
    }
  '';
in
{
  boot = {
    initrd.availableKernelModules = [
      "nvme"
      "virtio_pci"
      "virtio_scsi"
    ];
    # The consoles that Google Cloud shows.
    kernelParams = [
      "console=ttyS0,115200"
      "console=ttyAMA0,115200"
    ];
  };

  systemd.services = {
    # r[provider.metadata]
    locket-metadata = {
      description = "Reserves the metadata server for root";
      wantedBy = [ "sysinit.target" ];
      wants = [ "network-pre.target" ];
      before = [ "network-pre.target" ];
      unitConfig.DefaultDependencies = false;
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${lib.getExe pkgs.nftables} -f ${rules}";
      };
    };
    locket-credential = {
      description = "Stores the credential of the host";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      unitConfig = {
        ConditionVirtualization = "google";
        ConditionPathExists = "!${esp}/loader/credentials/locket-host.cred";
        RequiresMountsFor = esp;
      };
      serviceConfig = {
        Type = "oneshot";
        Restart = "on-failure";
        RestartSec = 5;
      };
      path = [ pkgs.curl ];
      script = ''
        mkdir -p ${esp}/loader/credentials
        curl --silent --show-error --fail --header "Metadata-Flavor: Google" --output ${esp}/locket.new \
          http://${metadata}/computeMetadata/v1/instance/attributes/locket
        sync ${esp}/locket.new
        mv ${esp}/locket.new ${esp}/loader/credentials/locket-host.cred
      '';
    };
  };
}
