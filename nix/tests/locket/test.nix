# The module `test`, which the hosts of `example/` have beside their own in a test.
{
  config,
  inputs,
  lib,
  pkgs,
  ...
}:
let
  locket = inputs.locket.packages.${pkgs.stdenv.hostPlatform.system}.default;
in
{
  imports = [ ./machine.nix ];
  # The driver numbers the machines by their names: `internet`, `server`, `workstation`.
  systemd.network.networks = lib.genAttrs' [ "2" "3" ] (number: {
    name = "vlan-${number}";
    value = {
      matchConfig.MACAddress = "52:54:00:12:01:0${number}";
      address = [ "192.168.1.${number}/24" ];
      # mDNS takes the default route.
      gateway = [ "192.168.1.1" ];
    };
  });
  networking.hosts."192.168.1.1" = [
    "api.cloudflare.com"
    "api.resend.com"
    "cache.nixos.org"
  ];
  # 90 s in place of 600 s.
  systemd.services.locket-connected.serviceConfig.ExecStart =
    lib.mkForce "${locket}/bin/locket host watch 90";
  # The target that wants the service below is not the default itself, but wanted by it, as on a machine with a desktop.
  systemd.defaultUnit = lib.mkIf (config.networking.hostName == "server") "graphical.target";
  # It needs a secret, and nothing starts it again after a failure.
  systemd.services.relay = lib.mkIf (config.networking.hostName == "server") {
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      LoadCredential = "relay:/run/secrets/mail/relay";
    };
    script = "test $(cat $CREDENTIALS_DIRECTORY/relay) = password";
  };
  # If the test asks for it, the boot goes on for 30 s after the daemon has connected.
  systemd.services.slow-boot = {
    wantedBy = [ "multi-user.target" ];
    unitConfig.ConditionPathExists = "/var/lib/slow-boot";
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      until test -e /run/locket/connected; do sleep 1; done
      sleep 30
    '';
  };
  # Its voices have 700 MB.
  services.speechd.enable = false;
  # What the user of the workstation runs. `nix` evaluates and builds nothing: it prints what the flake check has
  # evaluated, and everything is built.
  environment.systemPackages = [
    pkgs.git
    (lib.hiPrio (
      pkgs.writeShellScriptBin "nix" ''
        case "$*" in
          "eval --json .#"*) exec cat ~/evaluated/"''${3#.#}" ;;
          # Without arguments, it would build the default package.
          "build --no-link "*) ;;
          *) echo "error: nix $*" >&2; exit 1 ;;
        esac
      ''
    ))
  ];
  system.switch.inhibitors.test = lib.mkDefault "1";
  security.pki.certificateFiles = [ ./ca.pem ];
  # The cache of the test does not sign.
  nix.settings.require-sigs = false;
}
