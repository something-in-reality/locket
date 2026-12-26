# A nix-darwin host: the daemon `locket host`, `sshd` for its logins, and how it switches to another system.
#
# This module and the daemon share:
#
# - `/var/lib/locket/credential/locket`: the credential of the host.
# - `/nix/var/nix/profiles/locket`: the system to switch to. The daemon writes its secrets into the directory `/run/secrets`
#   and starts `locket-switch`, which activates it and then makes it the system of the next start.
# - `/var/log/<name>.log`: what the daemon `<name>` prints. The end of it is the reason of a failure.
# - `$LOCKET_SSHD`: `sshd` serves each connection to this address, and accepts the key in `/etc/ssh/locket_authorized_keys`, a
#   file that the daemon writes, for every user. For a Unix socket, the `sshd` of macOS can't begin a session, as its audit
#   needs the address of the peer.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.locket;
  daemon = "${lib.getExe' cfg.package "locket"} host";
  next = "/nix/var/nix/profiles/locket";
  sshd = {
    SockNodeName = "127.0.0.1";
    SockServiceName = "23522";
  };
in
{
  options.services.locket = {
    package = lib.mkOption {
      type = lib.types.package;
      description = "The package with `locket`.";
    };
    launcher = lib.mkOption {
      type = lib.types.path;
      default = "/usr/bin/env";
      description = "The program that starts an activation, whose command is its arguments. macOS grants Full Disk Access to it, by its path and its signature or hash.";
    };
  };

  config.launchd.daemons = {
    locket = {
      script = ''
        exec 2>> /var/log/locket.log
        /usr/bin/install -d -m 0700 /run/locket /run/secrets /var/lib/locket
        until [ -e /run/current-system ]; do sleep 1; done
        ${daemon} secrets
        exec ${daemon}
      '';
      environment.CREDENTIALS_DIRECTORY = "/var/lib/locket/credential";
      environment.LOCKET_SSHD = "${sshd.SockNodeName}:${sshd.SockServiceName}";
      environment.PATH = "${config.nix.package}/bin:${pkgs.coreutils}/bin:/usr/bin:/bin";
      serviceConfig.KeepAlive = true;
    };

    # The same in every system, so that an activation does not end it.
    locket-switch.serviceConfig.ProgramArguments = [
      cfg.launcher
      "/bin/sh"
      "-c"
      "{ ${next}/activate && ${next}/sw/bin/nix-env -p ${config.system.profile} --set $(cat ${next}/systemConfig); } > /var/log/locket-switch.log 2>&1"
    ];

    locket-sshd.serviceConfig = {
      ProgramArguments = [
        "/usr/sbin/sshd"
        "-i"
        "-oAuthenticationMethods=publickey"
        "-oAuthorizedKeysFile=/etc/ssh/locket_authorized_keys"
      ];
      Sockets.Listeners = sshd;
      inetdCompatibility.Wait = false;
      StandardErrorPath = "/dev/null";
    };
  };
}
