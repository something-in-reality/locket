# A belmont.service that starts while the system was switched to, and cannot start once the
# system is booted.
{
  nixos.systemd.services.belmont.serviceConfig.ExecStartPre = toString [
    "/run/current-system/sw/bin/sh -c"
    "'test \"$$(readlink /run/booted-system)\" != \"$$(readlink /run/current-system)\"'"
  ];
}
