# The host of the test, with a stand-in for `locket host`.
{
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  sshKeys = import "${modulesPath}/../tests/ssh-keys.nix" pkgs;

  daemon = pkgs.writeShellApplication {
    name = "locket";
    runtimeInputs = [ pkgs.iputils ];
    text = ''
      # The secrets in this test are files that name their system.
      if [ "''${2-}" = secrets ]; then
        mkdir -p /run/secrets/machine
        # The first system has none.
        cat "/var/lib/locket/secrets/$(basename "$(readlink -f /run/current-system)")" > /run/secrets/machine/token || true
        exit
      fi
      echo ${sshKeys.snakeOilEd25519PublicKey} > /run/locket/authorized_keys
      while :; do
        ping -q -c 1 -W 5 10.0.2.2 && touch /run/locket/connected
        sleep 10
      done &
      while :; do
        # The system of the current configuration, in the place of the log.
        path=$(cat /var/lib/locket/configuration || true)
        if [ "$path" != "''${last-}" ]; then
          last=$path
          mkdir -p /var/lib/locket/secrets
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
  imports = [ ../../../machine.nix ];

  services.locket.package = daemon;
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

  systemd.network.networks.ethernet = {
    matchConfig.Name = "eth0";
    address = lib.mkDefault [ "10.0.2.15/24" ];
  };
}
