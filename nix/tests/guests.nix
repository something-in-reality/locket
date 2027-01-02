# A NixOS host makes the disk of a guest and runs it, and the guest becomes a host of the locket.
#
# The host emulates the guest. The host itself needs a virtual machine with the processor's support, since a guest that is
# emulated twice exceeds the time limits of its services.
#
# The flake returns a description. The credential of the guest is in the place of its secret.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
  packages = self.packages.${platform};
  locket = packages.default;
  rootKey = lib.concatStringsSep " " (lib.replicate 23 "abandon" ++ [ "art" ]);

  flake = import ./evaluated.nix {
    inherit pkgs;
    outputs = {
      inherit (self) packages;
      locket = {
        log = {
          hosts = [ "server" ];
          storage = "file:///var/lib/locket/log";
          mirrors = [ ];
        };
        hosts = lib.genAttrs [ "guest" "server" ] (_: {
          inherit platform;
        });
      };
      secrets = { };
      legacyPackages.${platform} = {
        # No host can switch to it.
        hosts = lib.genAttrs [ "guest" "server" ] (_: {
          path = pkgs.writeText "system" "";
          secrets = { };
          public = false;
          addresses = { };
          records = [ ];
          saves = [ ];
        });
        apps.switch = {
          hosts = [
            "guest"
            "server"
          ];
          component = packages.switch;
          settings = { };
          secrets = { };
        };
        providers = { };
      };
    };
  };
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
  nodes.server = { config, ... }: {
    imports = [
      ../host-options.nix
      ./commands.nix
      (import ./no-cache.nix { inherit (import ./image.nix { inherit self pkgs; }) certificates; })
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
    environment.systemPackages = [
      locket
      pkgs.dnsmasq
      pkgs.git
    ];
    systemd.services.credentials = {
      requiredBy = [
        "locket.service"
        "systemd-vmspawn@guest.service"
      ];
      before = [
        "locket.service"
        "systemd-vmspawn@guest.service"
      ];
      environment.HOME = "/root";
      path = [
        config.nix.package
        pkgs.git
      ];
      serviceConfig.Type = "oneshot";
      serviceConfig.RemainAfterExit = true;
      script = ''
        mkdir -p ~/.config/locket /run/secrets/guests
        echo ${rootKey} > ~/.config/locket/root.key
        cp -rT --no-preserve=mode ${flake} ~/locket
        cd ~/locket
        git init -q && git add .
        git -c user.name=alice -c user.email=alice@example.org commit -qm first
        ${lib.getExe' locket "locket"} key guest > /run/secrets/guests/guest
        ${lib.getExe' locket "locket"} key server > /var/lib/credential.json
      '';
    };
    # The shell of the test needs a device, which appears late while the disk is made.
    systemd.services.backdoor.before = [ "systemd-vmspawn@guest.service" ];
    systemd.services.locket = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        ExecStart = "${lib.getExe' locket "locket"} host";
        LoadCredential = "locket:/var/lib/credential.json";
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
      server.wait_for_unit("credentials", timeout=long)

      # The address of `server`, as iroh looks it up.
      credential = json.loads(server.succeed("cat /var/lib/credential.json"))
      id = base64.b32encode(bytes.fromhex(credential["log_host"])).decode().rstrip("=")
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
          server.succeed("cd ~/locket && (locket deploy > ~/output 2>&1 &)")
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
