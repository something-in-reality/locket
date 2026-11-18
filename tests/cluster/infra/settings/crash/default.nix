# A system whose activation resets the machine at once, without syncing its disks.
{
  nixos.systemd.services.crash = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig.Type = "oneshot";
    script = "echo b > /proc/sysrq-trigger";
  };
}
