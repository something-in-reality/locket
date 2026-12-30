# A user whom Nix does not trust deploys two hosts of another platform. One is a mirror, and the other one, which has the log,
# is lost.
#
# `nix` prints descriptions in place of an evaluation, and builds. No public cache has the systems.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  locket = packages.default;
  rootKey = lib.concatStringsSep " " (lib.replicate 23 "abandon" ++ [ "art" ]);

  # The configurations: with one host, with a mirror, and with the mirror as the log host.
  describe =
    hosts: log: storage:
    pkgs.writeText "description" (
      builtins.toJSON {
        log = {
          hosts = [ log ];
          storage = "file://${storage}";
          mirrors = lib.remove "server" hosts;
        };
        hosts = lib.genAttrs hosts (_: {
          platform = "other-linux";
        });
      }
    );
  both = [
    "laptop"
    "server"
  ];
  first = describe [ "server" ] "server" "/var/lib/locket/log";
  second = describe both "server" "/var/lib/locket/log";
  last = describe both "laptop" "/var/lib/locket/mirror/storage";

  apps.switch = {
    hosts = both;
    component = packages.switch;
    settings = { };
    secrets = { };
    outputs = packages.switch;
  };
  # A vendor that does not answer.
  providers.google-cloud = {
    component = packages.google-cloud;
    outputs = packages.google-cloud;
    accounts = lib.genAttrs [ "compute" "iam" "storage" ] (_: "http://127.0.0.1:1");
    makes = "machines";
    resources = {
      project = "example";
      zone = "us-central1-a";
      image = "image";
      log = null;
      log_hosts = [ "server" ];
    };
  };
  # A provider of records that needs no request.
  providers.github = {
    component = packages.github;
    outputs = packages.github;
    accounts.api = "http://127.0.0.1:1";
    makes = "records";
    resources = { };
  };
  # The directory of the configuration has `host.nix`, a derivation for each host, and `description`.
  nix = pkgs.writeShellScriptBin "nix" ''
    case "$*" in
      "eval --json .#locket"*) cat description ;;
      "eval --json .#apps"*) echo '${builtins.toJSON apps}' ;;
      "eval --json .#providers"*)
        if [ -e google-cloud.secret ]; then echo '${
          builtins.toJSON { inherit (providers) google-cloud; }
        }'
        elif [ -e github.secret ]; then echo '${builtins.toJSON { inherit (providers) github; }}'
        else echo '{}'; fi
        ;;
      "eval --json .#hosts."*)
        name=''${3#.#hosts.}
        drv=$(nix-instantiate host.nix --argstr name $name 2> /dev/null)
        jq --null-input --arg path $(nix-store --query --outputs $drv) --arg outputs "$drv^*" --arg name $name \
          --argjson public $([ -e github.secret ] && echo true || echo false) \
          '$ARGS.named + { secrets: {}, addresses: {}, records: (if $public then [{ name: "example.org", type: "MX", content: "mail.example.org" }] else [] end), saves: ({ laptop: ["laptop", "laptop/mirror"] }[$name] // []) }'
        ;;
      *) exec ${lib.getExe pkgs.nix} "$@" ;;
    esac
  '';
  nixStore = pkgs.writeShellScriptBin "nix-store" ''
    if [ "$2" = https://cache.nixos.org ]; then printf '%s\n' "''${@:5}"; else exec ${pkgs.nix}/bin/nix-store "$@"; fi
  '';
  hostNix = pkgs.writeText "host.nix" ''
    { name }:
    derivation {
      name = "system-''${name}";
      system = builtins.currentSystem;
      builder = "/bin/sh";
      args = [ "-c" "echo ''${builtins.path { name = "source"; path = ./source; }} > $out" ];
    }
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
        cp -f ${second} description
        for host in server laptop; do locket key $host > $out/$host.json; done
        cp -f ${last} description
        locket key laptop > $out/last.json
      '';

  node =
    { name, modulesPath, ... }:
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
      nix.settings = {
        experimental-features = [
          "nix-command"
          "flakes"
        ];
        substituters = lib.mkForce [ ];
      };
      environment.systemPackages = [
        locket
        pkgs.git
        pkgs.jq
        pkgs.restic
        pkgs.socat
      ];
      services.openssh = {
        enable = true;
        startWhenNeeded = true;
        ports = [ ];
        authorizedKeysFiles = [ "/run/locket/authorized_keys" ];
      };
      systemd.sockets.sshd.listenStreams = [ "/run/sshd.socket" ];
      systemd.tmpfiles.rules = [ "C /var/lib/credential.json 0600 - - - ${credentials}/${name}.json" ];
      systemd.services.locket = {
        wantedBy = [ "multi-user.target" ];
        path = [ pkgs.nix ];
        environment.LOCKET_SSHD = "/run/sshd.socket";
        serviceConfig = {
          ExecStart = "${lib.getExe' locket "locket"} host";
          LoadCredential = "locket:/var/lib/credential.json";
          RuntimeDirectory = "locket";
          StateDirectory = "locket";
          StateDirectoryMode = "0700";
        };
      };
      users.users.alice.isNormalUser = true;
    };
in
pkgs.testers.runNixOSTest {
  name = "deploy";
  globalTimeout = 60 * 60;
  nodes = {
    server = node;
    laptop = {
      imports = [
        node
        (import ../mirror.nix { isDarwin = false; })
      ];
      services.locket.state = [ "/home/alice" ];
      # The test starts each backup and each copy.
      systemd.timers.restic-backups-state.wantedBy = lib.mkForce [ ];
      systemd.timers.mirror.wantedBy = lib.mkForce [ ];
      environment.systemPackages = [
        (lib.hiPrio nix)
        (lib.hiPrio nixStore)
      ];
    };
  };
  testScript = ''
    import datetime as dt

    long = dt.timedelta(minutes=10)
    copy = "/var/lib/locket/mirror"


    def alice(command, check=True):
        """Runs a command on `laptop`, in the directory of the configuration."""
        run = laptop.succeed if check else laptop.fail
        return run(f"runuser -l alice -c 'cd locket && {command}' 2>&1", timeout=long)


    def deploy(number):
        alice("git add . && git -c user.name=alice -c user.email=alice@example.org commit -qm change")
        laptop.succeed("runuser -l alice -c 'cd locket && (locket deploy > ~/output 2>&1 &)'")
        laptop.wait_until_succeeds(f"cat ~alice/output >&2; grep 'deployment {number}' ~alice/output", timeout=long)


    def files():
        """Returns the names of the files of the log."""
        return set(server.succeed("ls /var/lib/locket/log/log").split())


    for host in [server, laptop]:
        host.start()
        for _ in range(4):
            try:
                host.connect()
                break
            except RuntimeError as error:
                print(error)
    server.wait_for_file("/run/locket/backup", timeout=long)
    laptop.succeed("runuser -l alice -c 'mkdir -p .config/locket locket && echo ${rootKey} > .config/locket/root.key'")
    alice("cp ${hostNix} host.nix && cp -f ${first} description && echo 1 > source && echo { } > flake.nix && git init -q")

    with subtest("a repository on a host is a source"):
        flake = "{ inputs.blog.url = \"git+ssh://alice@server/home/alice/blog.git\"; outputs = _: { }; }"
        laptop.succeed(f"echo '{flake}' > ~alice/locket/flake.nix")
        alice("locket run alice@server git init --quiet --bare -b main blog.git")
        alice("git init -q -b main ~/blog && cd ~/blog && echo { outputs = _: { }\\; } > flake.nix && git add .")
        alice("cd ~/blog && git -c user.name=alice -c user.email=alice@example.org commit -qm first")
        alice("cd ~/blog && GIT_SSH_COMMAND=\"locket run\" git push -q alice@server:blog.git main")
        alice("git add . && locket update")
        alice("jq -e .nodes.blog.locked.rev flake.lock")

    with subtest("a new host builds its own system"):
        deploy(1)
        server.succeed("ls /nix/store | grep system-server$")

    with subtest("a connected host builds the system of another one, which receives it by the log"):
        alice("cp -f ${second} description")
        deploy(2)
        server.succeed("ls /nix/store | grep system-laptop$")
        laptop.wait_until_succeeds("ls /nix/store | grep system-laptop$", timeout=long)
        laptop.fail("ls /nix/store | grep system-server$")

    # r[provider.first]
    with subtest("a deployment that is refused makes no machine"):
        alice("printf token | locket secret seal google-cloud.secret")
        error = alice("locket deploy", check=False)
        assert "there are changes without a commit" in error and "asking" not in error, error
        alice("git reset -q && rm google-cloud.secret")

    # r[provider.diff]
    with subtest("what a deployment changes is printed while the address of a public host is unknown"):
        alice("printf token | locket secret seal github.secret")
        lines = alice("locket diff", check=False).splitlines()
        assert "  example.org MX mail.example.org" in lines, lines
        assert "! laptop       never saved" in lines, lines
        assert "the public host `laptop` has no IPv4 address yet" in lines[-1], lines
        alice("git reset -q && rm github.secret")

    with subtest("names what is not saved"):
        diff = alice("locket diff")
        assert "no changes\n! laptop       never saved\n! laptop/mirror never saved\n" in diff, diff
        laptop.succeed("echo 1 > /home/alice/notes")
        laptop.succeed("systemctl start restic-backups-state", timeout=long)
        laptop.succeed("systemctl start mirror", timeout=long)
        laptop.wait_until_succeeds("d=$(runuser -l alice -c 'cd locket && locket diff') && ! grep saved <<< $d", timeout=long)

    with subtest("only a mirror reads the storage"):
        # The first message of an SFTP client, which then waits for the answer.
        hello = r"{ printf '\0\0\0\5\1\0\0\0\3'; sleep 10; }"
        size = f"{hello} | {{ socat - UNIX:/run/locket/mirror || true; }} | wc -c"
        assert int(laptop.succeed(size)) > 0
        assert int(server.succeed(size)) == 0

    with subtest("keeps what a compaction has deleted"):
        alice("echo 2 > source")
        deploy(3)
        for host in [server, laptop]:
            host.succeed("date --set '32 days'")
        diff = alice("locket diff")
        assert "! laptop       last saved" in diff, diff
        before = files()
        server.succeed("systemctl restart locket")
        while before <= files():
            laptop.succeed("systemctl start mirror", timeout=long)
        laptop.succeed("systemctl start restic-backups-state", timeout=long)
        laptop.succeed("systemctl start mirror", timeout=long)
        deleted = set(laptop.succeed(f"ls {copy}/deleted/*/log").split())
        assert deleted & before - files(), deleted

    with subtest("the copy is a storage"):
        server.crash()
        laptop.succeed(
            f"restic --repo {copy}/storage/backup/laptop --password-file /var/lib/locket/backup.key check",
            f"restic --repo {copy}/storage/backup/laptop --password-file /var/lib/locket/backup.key"
            " restore latest --target /tmp/restored",
            "grep 1 /tmp/restored/home/alice/notes",
            timeout=long,
        )
        laptop.succeed("cp ${credentials}/last.json /var/lib/credential.json && systemctl restart locket")
        alice("cp -f ${last} description")
        log = alice("locket log")
        print(log)
        assert "deployment 3" in log and "saved@1/laptop/mirror" in log
  '';
}
