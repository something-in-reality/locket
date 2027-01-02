# A user whom Nix does not trust deploys two hosts of another platform. One is a mirror, and the other one, which has the log,
# is lost.
#
# No public cache has the systems. Every build, and every path that is added, finds too little free space, and the Nix daemon
# deletes what nothing uses.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
  packages = self.packages.${platform};
  locket = packages.default;
  image = import ./image.nix { inherit self pkgs; };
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

  providers = {
    # A vendor that does not answer.
    google-cloud = {
      component = "${packages.google-cloud}";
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
    github = {
      component = "${packages.github}";
      accounts.api = "http://127.0.0.1:1";
      makes = "records";
      resources = { };
    };
  };

  # Another program, which prints its arguments.
  other = pkgs.writeShellScriptBin "locket" "echo \"other $*\"";

  # The directory has the files `description` and `source`, too, and the secret of a provider that it declares. The file
  # `program` says that it names another program: `other`, or one that can't be built.
  flake = pkgs.writeText "flake.nix" ''
    {
      outputs =
        _:
        let
          read = file: builtins.fromJSON (builtins.readFile file);
          system =
            name:
            derivation {
              name = "built-''${name}";
              system = "${platform}";
              builder = "/bin/sh";
              args = [ "-c" "echo ''${builtins.path { name = "source"; path = ./source; }} > $out" ];
            };
          locket = read ./description;
          describe = builtins.mapAttrs (${builtins.readFile ../describe.nix});
        in
        {
          inherit locket;
          packages.${platform}.default =
            if !(builtins.pathExists ./program) then
              { type = "derivation"; outPath = "${locket}"; drvPath = (system "program").drvPath; }
            else if builtins.readFile ./program == "other\n" then
              { type = "derivation"; outPath = "${other}"; drvPath = (system "program").drvPath; }
            else
              derivation { name = "none"; system = "${platform}"; builder = "/bin/sh"; args = [ "-c" "exit 1" ]; };
          legacyPackages.${platform} = rec {
            descriptions = describe { inherit locket apps providers; secrets = { }; } // { hosts = describe hosts; };
            hosts = builtins.mapAttrs (name: _: {
              path = system name;
              derivation = (system name).drvPath;
              secrets = { };
              public = builtins.pathExists ./accounts/github/token.secret;
              addresses = { };
              records =
                if builtins.pathExists ./accounts/github/token.secret then
                  [ { name = "example.org"; type = "MX"; content = "mail.example.org"; } ]
                else
                  [ ];
              saves = if name == "laptop" then [ "laptop" "laptop/mirror" ] else [ ];
            }) (read ./description).hosts;
            apps.switch = {
              hosts = [ "laptop" "server" ];
              component = "${packages.switch}";
              derivation = (system "switch").drvPath;
              settings = { };
              secrets = { };
            };
            providers = builtins.mapAttrs (_: it: it // { derivation = (system "provider").drvPath; }) (
              builtins.intersectAttrs {
                ''${if builtins.pathExists ./accounts/google-cloud/token.secret then "google-cloud" else null} = { };
                ''${if builtins.pathExists ./accounts/github/token.secret then "github" else null} = { };
              } (builtins.fromJSON ${builtins.toJSON (builtins.toJSON providers)})
            );
          };
        };
    }
  '';

  node =
    { modulesPath, ... }:
    {
      imports = [
        "${modulesPath}/profiles/minimal.nix"
        ../state.nix
        ./commands.nix
      ];
      # The console of the driver's shell. systemd waits for it only for a limited time.
      boot.initrd.kernelModules = [ "virtio_console" ];
      virtualisation = {
        cores = 2;
        memorySize = 1536;
        # Without the other paths of the builder, which a collection would delete one by one.
        useNixStoreImage = true;
        writableStore = true;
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
        substituters = lib.mkForce [ ];
        min-free = 1000000000000000;
        min-free-check-interval = 0;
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
      systemd.services.locket = {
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
        (import ./no-cache.nix { inherit (image) certificates; })
      ];
      services.locket.state = [ "/home/alice" ];
      # The test starts each backup and each copy.
      systemd.timers.restic-backups-state.wantedBy = lib.mkForce [ ];
      systemd.timers.mirror.wantedBy = lib.mkForce [ ];
      # A collection keeps what the system references.
      system.extraDependencies = [
        flake
        first
        second
        last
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


    def join(host, description):
        """Gives a host its credential for a configuration."""
        alice(f"cp --no-preserve=mode {description} description && locket key {host.name} > ~/credential")
        credential = laptop.succeed("cat ~alice/credential")
        host.succeed(f"echo '{credential}' > /var/lib/credential.json && systemctl restart locket")
        host.wait_for_file("/run/locket/backup", timeout=long)


    def deploy(number):
        alice("git add . && git -c user.name=alice -c user.email=alice@example.org commit -qm change")
        laptop.succeed("runuser -l alice -c 'cd locket && (locket deploy > ~/output 2>&1 &)'")
        laptop.wait_until_succeeds(f"cat ~alice/output >&2; grep 'deployment {number}' ~alice/output", timeout=long)


    def is_built_by_server(system):
        """Checks that `server` has built a system, and `laptop` has not. A collection keeps the logs of the builds."""
        log = f"ls /nix/var/log/nix/drvs/*/*-{system}.drv*"
        server.succeed(log)
        laptop.fail(log)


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
    laptop.succeed("runuser -l alice -c 'mkdir -p .config/locket locket && echo ${rootKey} > .config/locket/root.key'")
    alice("cp --no-preserve=mode ${flake} flake.nix && echo 1 > source")
    alice("cp --no-preserve=mode ${second} description && git init -q && git add .")
    join(server, "${second}")
    join(laptop, "${second}")
    alice("cp -f ${first} description")

    with subtest("a repository on a host is a source"):
        url = "git+ssh://alice@server/home/alice/blog.git"
        laptop.succeed(f"sed -i '1a inputs.blog.url = \"{url}\";' ~alice/locket/flake.nix")
        alice("locket run alice@server git init --quiet --bare -b main blog.git")
        alice("git init -q -b main ~/blog && cd ~/blog && echo { outputs = _: { }\\; } > flake.nix && git add .")
        alice("cd ~/blog && git -c user.name=alice -c user.email=alice@example.org commit -qm first")
        alice("cd ~/blog && GIT_SSH_COMMAND=\"locket run\" git push -q alice@server:blog.git main")
        alice("git add . && locket update")
        alice("jq -e .nodes.blog.locked.rev flake.lock")

    with subtest("a new host builds its own system"):
        deploy(1)
        is_built_by_server("built-server")

    with subtest("a connected host builds the system of another one, which receives it by the log"):
        alice("cp -f ${second} description")
        deploy(2)
        is_built_by_server("built-laptop")
        laptop.wait_until_succeeds("ls /nix/store | grep built-laptop$", timeout=long)
        laptop.fail("ls /nix/store | grep built-server$")

    # r[deploy.program]
    with subtest("the program that the flake names takes the place of the installed one"):
        alice("echo other > program && git add program")
        assert alice("locket diff").endswith("other diff\n")
        assert alice("locket deploy --delete a/b").endswith("other deploy --delete a/b\n")
        alice("echo none > program")
        error = alice("locket diff", check=False)
        assert "the `locket` that the flake names can't be built" in error, error
        alice("git reset -q && rm program")

    # r[provider.first]
    with subtest("a deployment that is refused makes no machine"):
        alice("mkdir -p accounts/google-cloud && printf token | locket secret seal accounts/google-cloud/token.secret")
        error = alice("locket deploy", check=False)
        assert "there are changes without a commit" in error and "asking" not in error, error
        alice("git reset -q && rm -r accounts")

    # r[provider.diff]
    with subtest("what a deployment changes is printed while the address of a public host is unknown"):
        alice("mkdir -p accounts/github && printf token | locket secret seal accounts/github/token.secret")
        lines = alice("locket diff", check=False).splitlines()
        assert "  example.org MX mail.example.org" in lines, lines
        assert "! laptop       never saved" in lines, lines
        assert "the public host `laptop` has no IPv4 address yet" in lines[-1], lines
        alice("git reset -q && rm -r accounts")

    with subtest("names what is not saved"):
        diff = alice("locket diff")
        assert diff.endswith("\n! laptop       never saved\n! laptop/mirror never saved\n"), diff
        # These machines have no boot loader.
        # r[deploy.outcome]
        assert "! server       failed to switch: " in diff and "no changes" not in diff, diff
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
        join(laptop, "${last}")
        log = alice("locket log")
        print(log)
        assert "deployment 3" in log and "saved@1/laptop/mirror" in log
  '';
}
