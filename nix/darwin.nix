# A nix-darwin host: the daemon `locket host`, its secrets, `sshd` for its logins, and how it switches to another system.
#
# This module and `locket` share:
#
# - `/var/lib/locket/credential/locket`: the credential of the host.
# - `locket host secrets <system>`: decrypts the secrets of the system into the directory `/run/secrets`.
# - `/nix/var/nix/profiles/locket`: the system to switch to. The daemon starts `locket-switch`, which makes it the system of
#   the next start and activates it. If this fails, the previous system is that of the next start again.
# - `/var/log/<name>.log`: what the daemon `<name>` prints. The end of it is the reason of a failure.
# - `$LOCKET_SSHD`: `sshd` serves each connection to this address, and accepts the key in `/etc/ssh/locket/authorized_keys`, a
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
  credential = "/var/lib/locket/credential";
  next = "/nix/var/nix/profiles/locket";
  inherit (config.system) profile;
  set = "${next}/sw/bin/nix-env -p ${profile} --set";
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
    secrets = lib.mkOption {
      type = lib.types.attrsOf lib.types.path;
      description = "The encrypted secrets, by their paths in `/run/secrets`.";
    };
    launcher = lib.mkOption {
      type = lib.types.path;
      default = "/usr/bin/env";
      description = "The program that starts an activation, whose command is its arguments. macOS grants Full Disk Access to it, by its path and its signature or hash.";
    };
  };

  config = {
    launchd.daemons.locket = {
      script = ''
        exec >> /var/log/locket.log 2>&1
        /usr/bin/install -d -m 0700 /run/locket /run/secrets /var/lib/locket
        ${daemon} secrets ${profile}
        exec ${daemon}
      '';
      environment.CREDENTIALS_DIRECTORY = credential;
      environment.LOCKET_SSHD = "${sshd.SockNodeName}:${sshd.SockServiceName}";
      environment.PATH = "${config.nix.package}/bin:${pkgs.coreutils}/bin:/usr/bin:/bin";
      serviceConfig.KeepAlive = true;
    };

    # The same in every system, so that an activation does not end it.
    launchd.daemons.locket-switch.serviceConfig.ProgramArguments = [
      cfg.launcher
      "/bin/sh"
      "-c"
      "{ old=$(readlink -f ${profile}); ${set} $(cat ${next}/systemConfig) && ${next}/activate || { ${set} $old; false; }; } > /var/log/locket-switch.log 2>&1"
    ];

    launchd.daemons.locket-sshd.serviceConfig = {
      ProgramArguments = [
        "/usr/sbin/sshd"
        "-i"
        "-oAuthenticationMethods=publickey"
        "-oAuthorizedKeysFile=/etc/ssh/locket/authorized_keys"
      ];
      Sockets.Listeners = sshd;
      inetdCompatibility.Wait = false;
      StandardErrorPath = "/dev/null";
    };

    # Before the daemons of the system start. The first line changes the system with its secrets.
    system.activationScripts.extraActivation.text = ''
      # ${toString (lib.attrValues cfg.secrets)}
      rm -rf /run/secrets && mkdir -m 0700 /run/secrets
      CREDENTIALS_DIRECTORY=${credential} ${daemon} secrets "$systemConfig" || true
    '';
  };
}
