# The backup of two hosts, and the restore of one of them on a second machine.
#
# `nix` and `nix-store` are stand-ins: the configuration has two hosts, and each system is in the public cache.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  locket = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
  rootKey = lib.concatStringsSep " " (lib.replicate 23 "abandon" ++ [ "art" ]);

  description = {
    log = {
      hosts = [ "server" ];
      storage = "file:///var/lib/locket/log";
      mirrors = [ ];
    };
    hosts = lib.genAttrs [ "server" "workstation" ] (_: {
      platform = pkgs.stdenv.hostPlatform.system;
    });
  };
  host = {
    path = "/nix/store/00000000000000000000000000000000-system";
    secrets = { };
    public = false;
    addresses = { };
    records = [ ];
    saves = [ ];
    outputs = "";
  };
  nix = pkgs.writeShellScriptBin "nix" ''
    case "$*" in
      "eval --json .#locket"*) echo '${builtins.toJSON description}' ;;
      "eval --json .#hosts."*) echo '${builtins.toJSON host}' ;;
      "eval --json .#apps"*) echo '{}' ;;
      # Without arguments, it would build the default package.
      "build --no-link "*) ;;
      *) echo "error: nix $*" >&2; exit 1 ;;
    esac
  '';
  nixStore = pkgs.writeShellScriptBin "nix-store" ''
    if [ "$2" = --requisites ]; then echo "$3"; fi
  '';

  # The directory of the user, with the root key and the credentials of the hosts.
  user =
    pkgs.runCommand "user"
      {
        nativeBuildInputs = [
          locket
          nix
        ];
      }
      ''
        mkdir -p $out/locket && cd $out
        echo ${rootKey} > locket/root.key
        touch flake.nix
        export XDG_CONFIG_HOME=$out
        for host in server workstation; do locket key $host > $host.json; done
      '';

  node =
    { credential, uid }:
    { modulesPath, pkgs, ... }:
    {
      imports = [
        "${modulesPath}/profiles/minimal.nix"
        ../state.nix
      ];
      # The console of the driver's shell. systemd waits for it only for a limited time.
      boot.initrd.kernelModules = [ "virtio_console" ];
      virtualisation = {
        cores = 2;
        memorySize = 1536;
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
        (lib.hiPrio nix)
      ];
      systemd.services.locket = {
        wantedBy = [ "multi-user.target" ];
        serviceConfig = {
          ExecStart = "${lib.getExe' locket "locket"} host";
          LoadCredential = "locket:${user}/${credential}.json";
          RuntimeDirectory = "locket";
          StateDirectory = "locket";
          StateDirectoryMode = "0700";
        };
      };

      # The test starts each backup.
      systemd.timers.restic-backups-state.wantedBy = lib.mkForce [ ];

      # Writes each number to one file and then to another. restic reads a large file between them.
      users.users.counter = {
        inherit uid;
        isSystemUser = true;
        group = "counter";
      };
      users.groups.counter.gid = uid;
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
      services.locket.state = [
        "/home/alice"
        "/var/lib/counter"
      ];
      services.locket.exclude = [ "/home/*/.cache" ];
    };
in
pkgs.testers.runNixOSTest {
  name = "state";
  globalTimeout = 60 * 60;
  nodes = {
    server = node {
      credential = "server";
      uid = 900;
    };
    workstation = node {
      credential = "workstation";
      uid = 900;
    };
    # Has the credential of `workstation`, and another number for the same user.
    replacement = node {
      credential = "workstation";
      uid = 901;
    };
  };
  testScript = ''
    import datetime as dt

    long = dt.timedelta(minutes=10)
    storage = "/var/lib/locket/log/backup"


    def start(host):
        """Starts a machine and waits for the daemon. The driver allows 300 s, and an emulated machine can need longer."""
        host.start()
        for _ in range(4):
            try:
                host.connect()
                break
            except RuntimeError as error:
                print(error)
        host.wait_for_file("/run/locket/backup", timeout=long)


    def events(key):
        return workstation.succeed(f"cd ~/user && XDG_CONFIG_HOME=$PWD locket log | grep '{key}'", timeout=long)


    def back_up(host):
        host.succeed("systemctl start restic-backups-state", timeout=long)


    def snapshots(host):
        """Returns the ids of the backups, from the first to the last."""
        return host.succeed("restic-state snapshots --json | jq -r .[].short_id", timeout=long).split()


    def is_consistent(host, directory):
        """Asserts that the files are those of one instant."""
        a, c = (int(host.succeed(f"cat {directory}/{name}")) for name in ["a", "c"])
        print(directory, a, c)
        assert a - c in [0, 1]


    for host in [server, workstation]:
        start(host)
        host.succeed("systemctl start counter", "runuser -u alice -- sh -c 'echo 1 > /home/alice/notes'")
    workstation.succeed("mkdir -p /home/alice/.cache && echo 1 > /home/alice/.cache/file")
    workstation.succeed(
        "cp -r --no-preserve=mode ${user} ~/user",
        "cd ~/user && git init -q && git add flake.nix",
        "cd ~/user && git -c user.name=alice -c user.email=alice@example.org commit -qm first",
    )
    workstation.succeed(
        "cd ~/user && (PATH=${nixStore}/bin:$PATH XDG_CONFIG_HOME=$PWD locket deploy > ~/output 2>&1 &)"
    )
    workstation.wait_until_succeeds("grep 'deployment 1' ~/output", timeout=long)
    workstation.wait_for_file("/var/lib/counter/c", timeout=long)
    server.wait_for_file("/var/lib/counter/c", timeout=long)

    with subtest("the same configuration has no changes"):
        diff = workstation.succeed("cd ~/user && XDG_CONFIG_HOME=$PWD locket diff", timeout=long)
        assert diff == "no changes\n", diff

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
            "key=$(printf %02x $(cd ${user} && XDG_CONFIG_HOME=${user} locket key workstation | jq '.key[]'));"
            " export RESTIC_PASSWORD=$({ echo $key | xxd -r -p; printf backup; }"
            " | b3sum --no-names --derive-key 'locket 2026-12-26 derived key');"
            f" {restic}",
            timeout=long,
        )

    with subtest("restores a host on a second machine"):
        workstation.shutdown()
        start(replacement)
        # The first connection can end while the network is still changing.
        replacement.wait_until_succeeds("restic-state snapshots", timeout=long)
        replacement.succeed("restic-state restore latest --target / --ownership-by-name", timeout=long)
        is_consistent(replacement, "/var/lib/counter")
        replacement.succeed(
            "test $(stat -c %U /var/lib/counter/a) = counter",
            "test $(stat -c %U /home/alice/notes) = alice",
            "test $(stat -c %s /home/alice/large) = 300000000",
        )
        replacement.succeed("systemctl start counter", "sleep 5", "systemctl is-active counter")
  '';
}
