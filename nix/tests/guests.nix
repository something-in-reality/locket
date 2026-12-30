# A NixOS host makes the disk of a guest and runs it, and the guest becomes a host of the locket.
#
# The host emulates the guest. The host itself needs a virtual machine with the processor's support, since a guest that is
# emulated twice exceeds the time limits of its services.
#
# `nix` prints a description in place of an evaluation. The credential of the guest is in the place of its secret.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  locket = packages.default;
  rootKey = lib.concatStringsSep " " (lib.replicate 23 "abandon" ++ [ "art" ]);

  description = builtins.toJSON {
    log = {
      hosts = [ "server" ];
      storage = "file:///var/lib/locket/log";
      mirrors = [ ];
    };
    hosts = lib.genAttrs [ "guest" "server" ] (_: {
      platform = pkgs.stdenv.hostPlatform.system;
    });
  };
  # No host switches to it.
  host = builtins.toJSON {
    path = "/nix/store/00000000000000000000000000000000-system";
    secrets = { };
    public = false;
    addresses = { };
    records = [ ];
    saves = [ ];
    outputs = "";
  };
  apps.switch = {
    hosts = [
      "guest"
      "server"
    ];
    component = packages.switch;
    settings = { };
    secrets = { };
    outputs = "";
  };
  nix = pkgs.writeShellScriptBin "nix" ''
    case "$*" in
      "eval --json .#locket"*) echo '${description}' ;;
      "eval --json .#apps"*) echo '${builtins.toJSON apps}' ;;
      "eval --json .#providers"*) echo '{}' ;;
      "eval --json .#hosts."*) echo '${host}' ;;
      "build "*) ;;
      *) echo "error: nix $*" >&2; exit 1 ;;
    esac
  '';
  # The public cache has the system.
  nixStore = pkgs.writeShellScriptBin "nix-store" ''
    if [ "$2" = --requisites ]; then echo "$3"; fi
  '';
  credentials =
    pkgs.runCommand "credentials"
      {
        nativeBuildInputs = [
          locket
          nix
        ];
      }
      ''
        mkdir -p $out locket && touch flake.nix
        echo ${rootKey} > locket/root.key
        export XDG_CONFIG_HOME=$PWD
        for host in guest server; do locket key $host > $out/$host; done
      '';
  image = (import ../image.nix { inherit self pkgs; }).extendModules {
    modules = [
      {
        # Whether the gateway leads to the loopback address of `server`, and the guest reaches those of a metadata server.
        systemd.services.gateway = {
          wantedBy = [ "multi-user.target" ];
          wants = [ "network-online.target" ];
          after = [ "network-online.target" ];
          script = ''
            for it in 10.0.2.2 169.254.169.254 [fd20:ce::254]; do
              if ${lib.getExe pkgs.curl} --silent --max-time 60 "http://$it:8000"; then
                echo "$it answers"
              else
                echo "$it does not answer"
              fi
            done
          '';
        };
        # `systemd-vmspawn` writes the console to the journal of `server`.
        services.journald.settings.Journal.ForwardToConsole = true;
      }
    ];
  };
in
pkgs.testers.runNixOSTest {
  name = "guests";
  globalTimeout = 55 * 60;
  nodes.server = {
    imports = [
      ../host-options.nix
      (import ../guests.nix {
        isDarwin = false;
        definitionsFor = _: image.config.system.build.definitions;
      })
    ];
    services.locket.guests.guest = {
      memory = 1;
      disk = 6;
    };
    specialisation.without.configuration.services.locket.guests = lib.mkForce { };

    virtualisation = {
      cores = 4;
      diskSize = 10 * 1024;
      memorySize = 3 * 1024;
    };
    networking.nameservers = [ "127.0.0.53" ];
    networking.interfaces.lo = {
      ipv4.addresses = [
        {
          address = "169.254.169.254";
          prefixLength = 32;
        }
      ];
      ipv6.addresses = [
        {
          address = "fd20:ce::254";
          prefixLength = 128;
        }
      ];
    };
    systemd.services.loopback = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart = "${lib.getExe pkgs.python3Minimal} -m http.server --bind :: 8000";
    };
    systemd.tmpfiles.rules = [
      "C /run/secrets/guests/guest 0600 - - - ${credentials}/guest"
    ];
    environment.systemPackages = [
      locket
      pkgs.dnsmasq
      pkgs.git
      (lib.hiPrio nix)
      (lib.hiPrio nixStore)
    ];
    # The shell of the test needs a device, which appears late while the disk is made.
    systemd.services.backdoor.before = [ "systemd-vmspawn@guest.service" ];
    systemd.services.locket = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        ExecStart = "${lib.getExe' locket "locket"} host";
        LoadCredential = "locket:${credentials}/server";
        RuntimeDirectory = "locket";
        StateDirectory = "locket";
        StateDirectoryMode = "0700";
      };
    };
  };
  testScript =
    { nodes, ... }:
    ''
      import base64
      import datetime as dt
      import json

      long = dt.timedelta(minutes=40)
      disk = "/var/lib/machines/guest.raw"
      unit = "systemd-vmspawn@guest"

      server.wait_for_unit("multi-user.target", timeout=long)
      server.wait_for_open_port(8000, timeout=long)

      # The address of `server`, as iroh looks it up.
      with open("${credentials}/guest") as file:
          id = base64.b32encode(bytes.fromhex(json.load(file)["log_host"])).decode().rstrip("=")
      id = id.translate(str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567", "ybndrfg8ejkmcpqxot1uwisza345h769"))
      port = server.wait_until_succeeds("ss -Hulnp4 | grep locket | grep -v :5353 | grep -oP '0.0.0.0:\\K[1-9][0-9]*'", timeout=long)
      address = "${nodes.server.networking.primaryIPAddress}"
      record = f"_iroh.{id}.dns.iroh.link,addr={address}:{port.split()[0]}"
      server.succeed(f"dnsmasq --no-resolv --bind-interfaces --listen-address=127.0.0.53 --txt-record={record}")

      # r[guest.credential]
      with subtest("a host makes the disk of a guest and starts it"):
          server.wait_for_unit(unit, timeout=long)
          server.succeed(f"test $(stat -c %s {disk}) = $((6 << 30))", "machinectl status guest")
          assert server.succeed("stat -c %a /var/lib/machines").strip() == "700"

      with subtest("the guest joins the locket"):
          server.succeed(
              "mkdir -p ~/.config/locket ~/locket && echo ${rootKey} > ~/.config/locket/root.key",
              "cd ~/locket && touch flake.nix && git init -q && git add . && "
              "git -c user.name=alice -c user.email=alice@example.org commit -qm first",
              "cd ~/locket && (locket deploy > ~/output 2>&1 &)",
          )
          server.wait_until_succeeds("cat ~/output >&2; grep 'deployment 1' ~/output", timeout=long)
          server.wait_until_succeeds("cd ~/locket && locket log | grep connected@1/guest", timeout=long)
          # r[provider.metadata]
          for it in ["10.0.2.2", "169.254.169.254", "[fd20:ce::254]"]:
              server.succeed(f"curl -sSf http://{it.replace('10.0.2.2', '127.0.0.1')}:8000")
              server.wait_until_succeeds(f"journalctl -u {unit} | grep -F '{it} does not answer'", timeout=long)

      # r[guest.disk]
      with subtest("a guest that is no longer declared stops, and its disk stays"):
          before = server.succeed(f"stat -c %i {disk}")
          server.succeed("/run/current-system/specialisation/without/bin/switch-to-configuration test", timeout=long)
          server.fail(f"systemctl is-active {unit}")
          server.fail("pgrep qemu")
          assert server.succeed(f"stat -c %i {disk}") == before

      with subtest("a disk that exists is used again"):
          server.succeed("/run/booted-system/bin/switch-to-configuration test", timeout=long)
          server.wait_for_unit(unit, timeout=long)
          assert server.succeed(f"stat -c %i {disk}") == before
    '';
}
