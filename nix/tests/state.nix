# The backup of two hosts, and the restore of a directory.
#
# The configuration has two hosts, whose systems are empty files, and no public cache has them.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
  locket = self.packages.${platform}.default;
  image = import ./image.nix { inherit self pkgs; };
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
        hosts = lib.genAttrs [ "server" "workstation" ] (_: {
          inherit platform;
        });
      };
      secrets = { };
      legacyPackages.${platform} = {
        hosts = lib.genAttrs [ "server" "workstation" ] (name: rec {
          path = pkgs.writeText "system-${name}" "";
          derivation = path.drvPath;
          secrets = { };
          public = false;
          addresses = { };
          records = [ ];
          saves = [ ];
        });
        apps = { };
        providers = { };
      };
    };
  };

  node =
    { modulesPath, pkgs, ... }:
    {
      imports = [
        "${modulesPath}/profiles/minimal.nix"
        ../state.nix
        ./commands.nix
        (import ./no-cache.nix { inherit (image) certificates; })
      ];
      # The console of the driver's shell. systemd waits for it only for a limited time.
      boot.initrd.kernelModules = [ "virtio_console" ];
      virtualisation = {
        cores = 2;
        memorySize = 1536;
        additionalPaths = [ flake ];
      };
      networking = {
        firewall.enable = false;
        # mDNS takes the default route.
        defaultGateway = {
          address = "192.168.1.254";
          interface = "eth1";
        };
      };
      environment.systemPackages = [
        locket
        pkgs.b3sum
        pkgs.git
        pkgs.jq
        pkgs.restic
        pkgs.xxd
      ];
      systemd.services.locket = {
        serviceConfig = {
          ExecStart = "${lib.getExe' locket "locket"} host";
          LoadCredential = "locket:/var/lib/credential.json";
          RuntimeDirectory = "locket";
          StateDirectory = "locket";
          StateDirectoryMode = "0700";
        };
      };

      # The test starts each backup.
      systemd.timers.restic-backups-state.wantedBy = lib.mkForce [ ];

      # Writes each number to one file and then to another. restic reads a large file between them.
      users.users.counter = {
        isSystemUser = true;
        group = "counter";
      };
      users.groups.counter = { };
      systemd.services.counter = {
        serviceConfig = {
          User = "counter";
          StateDirectory = "counter";
        };
        script = ''
          cd /var/lib/counter
          [ -e b ] || head -c 100000000 /dev/urandom > b
          number=$(cat a || echo 0)
          while :; do
            number=$((number + 1))
            echo $number > new; mv new a
            echo $number > new; mv new c
          done
        '';
      };
      users.users.alice.isNormalUser = true;
      services.locket.users = [ "alice" ];
      services.locket.state = [ "/home/alice" ];
    };
in
pkgs.testers.runNixOSTest {
  name = "state";
  globalTimeout = 60 * 60;
  nodes = {
    server = node;
    workstation = node;
  };
  testScript = ''
    import datetime as dt

    long = dt.timedelta(minutes=10)
    storage = "/var/lib/locket/log/backup"


    def start(host):
        """Starts a machine. The driver allows 300 s, and an emulated machine can need longer."""
        host.start()
        for _ in range(4):
            try:
                host.connect()
                break
            except RuntimeError as error:
                print(error)


    def events(key):
        return workstation.succeed(f"cd ~/user && XDG_CONFIG_HOME=$PWD locket log | grep '{key}'", timeout=long)


    def back_up(host):
        host.succeed("systemctl start restic-backups-state", timeout=long)


    def snapshots(host):
        """Returns the ids of the backups, from the first to the last."""
        return host.succeed("restic-state snapshots --json | jq -r .[].short_id", timeout=long).split()


    for host in [server, workstation]:
        start(host)
    for host in [server, workstation]:
        host.succeed("mkdir -p ~/user/locket && cd ~/user && cp --no-preserve=mode ${flake}/* .")
        host.succeed("echo ${rootKey} > ~/user/locket/root.key")
        key = f"cd ~/user && XDG_CONFIG_HOME=$PWD locket key {host.name}"
        host.succeed(f"{key} > /var/lib/credential.json && systemctl start locket", timeout=long)
        host.wait_for_file("/run/locket/backup", timeout=long)
        host.succeed("systemctl start counter", "runuser -u alice -- sh -c 'echo 1 > /home/alice/notes'")
    workstation.succeed("mkdir -p /home/alice/.cache && echo 1 > /home/alice/.cache/file")
    workstation.succeed(
        "cd ~/user && git init -q && git add flake.nix outputs.json",
        "cd ~/user && git -c user.name=alice -c user.email=alice@example.org commit -qm first",
    )
    workstation.succeed(
        "cd ~/user && (XDG_CONFIG_HOME=$PWD locket deploy > ~/output 2>&1 &)"
    )
    workstation.wait_until_succeeds("grep 'deployment 1' ~/output", timeout=long)
    workstation.wait_for_file("/var/lib/counter/c", timeout=long)
    server.wait_for_file("/var/lib/counter/c", timeout=long)

    # Without an app that decides the steps, no host switches.
    # r[deploy.outcome]
    with subtest("the same configuration changes nothing, and the hosts have not switched to it"):
        diff = workstation.succeed("cd ~/user && XDG_CONFIG_HOME=$PWD locket diff", timeout=long)
        assert diff == "! server       has not switched yet\n! workstation  has not switched yet\n", diff

    with subtest("each host has a repository of its own"):
        back_up(server)
        back_up(workstation)
        assert server.succeed(f"ls {storage}").split() == ["server", "workstation"]
        assert len(snapshots(server)) == len(snapshots(workstation)) == 1
        workstation.succeed("test $(systemctl show --property=FreezerState --value counter) = running")

    with subtest("restores a directory as it was at a time"):
        workstation.succeed("echo 2 > /home/alice/notes; echo 2 > /home/alice/more")
        back_up(workstation)
        # Without the tag, the next backup of the same hour replaces it.
        workstation.succeed("restic-state tag --add keep latest", timeout=long)
        first, second = snapshots(workstation)
        workstation.succeed(
            f"restic-state restore {first}:/home/alice --target /home/alice --delete --exclude .cache", timeout=long
        )
        workstation.succeed("grep 1 /home/alice/notes", "test ! -e /home/alice/more")
        workstation.succeed(f"restic-state restore {second}:/home/alice --target /tmp/second", timeout=long)
        workstation.succeed("grep 2 /tmp/second/notes", "test -e /tmp/second/more", "test ! -e /tmp/second/.cache")

    with subtest("reports a backup that is killed, and continues with the next one"):
        workstation.succeed("head -c 300000000 /dev/urandom > /home/alice/large")
        size = f"du -sm {storage}/workstation | cut -f1"
        before = int(server.succeed(size))
        workstation.succeed("systemctl start --no-block restic-backups-state")
        server.wait_until_succeeds(f"test $({size}) -gt {before + 50}", timeout=long)
        workstation.succeed("test $(systemctl show --property=SubState --value restic-backups-state) = start")
        workstation.succeed("systemctl kill --signal=KILL restic-backups-state")
        workstation.wait_until_succeeds("systemctl is-failed restic-backups-state", timeout=long)
        workstation.succeed("test $(systemctl show --property=FreezerState --value counter) = running")
        workstation.wait_until_succeeds("systemctl is-active counter")
        workstation.sleep(15)
        print(events("failed-unit@1/workstation/restic-backups-state.service"))
        server.wait_until_fails("pgrep rclone")
        assert snapshots(workstation) == [first, second]
        back_up(workstation)
        assert len(snapshots(workstation)) == 3
        workstation.succeed("restic-state check", timeout=long)

    with subtest("the daemon runs without the password file, and writes it later"):
        # A file can't replace a directory.
        workstation.succeed("rm /var/lib/locket/backup.key && mkdir /var/lib/locket/backup.key")
        workstation.succeed("systemctl restart locket")
        workstation.wait_until_succeeds("journalctl -u locket | grep 'there is no backup'", timeout=long)
        workstation.wait_for_file("/run/locket/connected", timeout=long)
        workstation.fail("systemctl start restic-backups-state", timeout=600)
        workstation.succeed("test $(systemctl show --property=NRestarts --value locket) = 0")
        workstation.succeed("rmdir /var/lib/locket/backup.key")
        workstation.wait_for_file("/run/locket/backup", timeout=long)
        back_up(workstation)

    with subtest("rejects another password"):
        restic = f"restic --repo {storage}/workstation snapshots"
        status, _ = server.execute(f"RESTIC_PASSWORD_FILE=/var/lib/locket/backup.key {restic}", timeout=600)
        assert status == 12

    with subtest("the root key and the storage suffice"):
        server.succeed(
            "key=$(printf %02x $(cd ~/user && XDG_CONFIG_HOME=$PWD locket key workstation | jq '.key[]'));"
            " export RESTIC_PASSWORD=$({ echo $key | xxd -r -p; printf backup; }"
            " | b3sum --no-names --derive-key 'locket 2026-12-26 derived key');"
            f" {restic}",
            timeout=long,
        )
  '';
}
