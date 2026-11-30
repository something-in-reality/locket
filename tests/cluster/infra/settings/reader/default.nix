# A unit that reads the secret /home/tester/greeting ten times a second, and appends what it reads
# to /var/lib/reader/log, with the time, each time that changes: the greeting, or `absent`.
{
  nixos.systemd.services.reader = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig.StateDirectory = "reader";
    script = ''
      last=
      while :; do
        now=$(cat /home/tester/greeting 2> /dev/null || echo absent)
        if [ "$now" != "$last" ]; then
          echo "$(date +%s.%N) $now" >> /var/lib/reader/log
          last=$now
        fi
        sleep 0.1
      done
    '';
  };
}
