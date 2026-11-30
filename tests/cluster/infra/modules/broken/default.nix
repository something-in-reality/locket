# A belmont.service that cannot start.
{ nixos.systemd.services.belmont.serviceConfig.ExecStartPre = "/run/current-system/sw/bin/false"; }
