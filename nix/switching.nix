# The tests of switching on a machine that boots, `nix build .#switching`: nixpkgs' test driver runs
# the host of switching/locket.nix in QEMU, from the disk that modules/image.nix writes, with UEFI,
# systemd-boot, systemd, `locketd` and the release's components as every host has them. Its first files
# are those of `locket key credential`, and a user of it deploys each of `systems`, without the locket's
# key but where a host joins, or where the other release made the declaration before.
#
# The disk has the release of locket `before`, whose command makes the first files. The command of this one
# deploys the systems, each of which is this one's, so the first of them is an upgrade. The command of `before`
# then deploys the first system again, which is the way back.
#
# A host keeps a system once another host of the locket has answered it. The locket has the machine
# alone, which is then answered at once, or the host `other` too, which does not exist, so that nobody
# ever answers. A reboot ends QEMU, and the test starts it again from the same disk and firmware
# variables, so the test sees each reboot that the machine makes by itself.
#
# The machine differs from a host in what `test` configures, and in this:
#
# - The systems it is declared are in its disk's store, so it fetches nothing, and its builder
#   builds nothing.
# - It reaches no network.
# - Its command's `nix` evaluates nothing: it answers with what the driver evaluated of the flake,
#   whose derivations the driver writes to the machine's store, as an evaluation does.
# - A counted boot waits `confirmTimeout` for its confirmation, not the release's ten minutes.
#
# It is a package and no check, so neither the gate nor `nix flake check` runs it: QEMU needs
# hardware virtualization, and the machine's systems and its disk an aarch64-linux builder. A Mac
# with nix's feature `apple-virt` runs it once they are in its store.
{ self, inputs, ... }:
let
  inherit (inputs.nixpkgs) lib;

  linux = "aarch64-linux";

  # The release of locket before this one.
  before = builtins.getFlake "github:something-in-reality/locket/320df31684b39afc7de461f814fc81440df9c65b";

  # The file of the machine that has what its command's nix prints.
  evaluation = "/etc/printed.json";

  # The longest that a counted boot waits for its confirmation, in seconds: longer than the machine
  # takes to start `nixos`.
  confirmTimeout = 60;

  # What the release of locket `flake` makes of the locket of this test.
  outputs =
    flake:
    flake.lib.outputs {
      self = if flake.outPath == before.outPath then ./switching/before else ./switching;
    };

  # The machine by the release of locket `flake`.
  machine = flake: (outputs flake).nixosConfigurations.machine;

  # The command of the release `flake`, whose nix evaluates nothing.
  command =
    flake: pkgs:
    pkgs.writeShellApplication {
      name = "locket";
      runtimeInputs = [ (pkgs.writeShellScriptBin "nix" "exec cat ${evaluation}") ];
      text = ''exec ${lib.getExe flake.packages.${linux}.default} "$@"'';
    };

  # What each system of the machine by the release `flake` has beside a host's.
  test =
    flake:
    {
      config,
      pkgs,
      modulesPath,
      ...
    }:
    {
      # The driver's shell on the machine, and the journal on its serial console.
      imports = [ "${modulesPath}/testing/test-instrumentation.nix" ];

      # A host's own command line, less the console `hvc0`, which the driver's shell uses.
      boot.kernelParams = lib.mkForce (
        lib.remove "console=hvc0" (machine flake).config.boot.kernelParams
      );

      environment.systemPackages = [ (lib.hiPrio (command flake pkgs)) ];

      systemd.services.locket-boot-check.serviceConfig.TimeoutStartSec = lib.mkForce confirmTimeout;

      systemd.services.beside = {
        wantedBy = [ "multi-user.target" ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = lib.getExe' pkgs.coreutils "true";
        };
      };
    };

  # The machine's system by the release `flake`, with `module`.
  system =
    flake: module:
    (machine flake).extendModules {
      modules = [
        (test flake)
        module
      ];
    };

  # The configurations of the systems the machine is declared, by name.
  systems = lib.mapAttrs (_: module: (system self module).config) {
    # Changes a unit, and `locketd`'s own, so the activation restarts it.
    next = {
      systemd.services.beside.environment.SYSTEM = "next";
      systemd.services.locket.environment.SYSTEM = "next";
    };
    # Changes the unit again.
    later.systemd.services.beside.environment.SYSTEM = "later";
    # Has a unit that does not start, so its activation fails.
    broken =
      { pkgs, ... }:
      {
        systemd.services.broken = {
          wantedBy = [ "multi-user.target" ];
          serviceConfig = {
            Type = "oneshot";
            ExecStart = lib.getExe' pkgs.coreutils "false";
          };
        };
      };
    # Has another Linux command line, so the machine reboots into it.
    rebooted.boot.kernelParams = lib.mkForce [ "locket.system=rebooted" ];
  };

  # The disk, with the system the machine first boots, and the others in its store.
  disk =
    (system before {
      imports = [ "${before}/nix/modules/image.nix" ];
      image.repart.compression.enable = lib.mkForce false;
      system.extraDependencies = map (config: config.system.build.toplevel) (lib.attrValues systems);
    }).config;

  # The flake's `locket` by the release `flake`, with the machine's system of the configuration `config`,
  # as the command reads it: with the machine alone, and with the host `other`.
  printed =
    flake: config:
    let
      evaluated = (outputs flake).locket;
      inherit (config.system.build) toplevel;
      host =
        evaluated.hosts.machine
        // {
          system = {
            path = toplevel.outPath;
            derivation = toplevel.drvPath;
          };
        }
        // lib.optionalAttrs (evaluated.hosts.machine ? boots) {
          boots = import ./boots.nix { inherit config lib; };
        };
      of =
        others:
        evaluated
        // {
          locket = evaluated.locket // {
            hosts = evaluated.locket.hosts // lib.genAttrs others (_: evaluated.locket.hosts.machine);
          };
          hosts = {
            machine = host;
          }
          // lib.genAttrs others (_: host);
        };
    in
    lib.mapAttrs (_: value: builtins.unsafeDiscardStringContext (builtins.toJSON value)) {
      alone = of [ ];
      unanswered = of [ "other" ];
    };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages = lib.optionalAttrs pkgs.stdenv.hostPlatform.isAarch64 {
        switching = pkgs.testers.runNixOSTest {
          name = "switching";

          # QEMU's machine, which boots `disk` and nothing of this configuration.
          nodes.machine.virtualisation = {
            memorySize = 1024;
            useEFIBoot = true;
            directBoot.enable = false;
            mountHostNixStore = false;
            restrictNetwork = true;
          };

          testScript =
            { nodes, ... }:
            let
              configs = systems // {
                first = disk;
              };
              declared = lib.mapAttrs (_: config: config.system.build.toplevel) configs;
              files = lib.mapAttrs (
                name: config:
                lib.mapAttrs (hosts: json: "${pkgs.writeText "${name}-${hosts}.json" json}") (
                  printed (if name == "first" then before else self) config
                )
              ) configs;
              derivations = map (toplevel: builtins.unsafeDiscardOutputDependency toplevel.drvPath) (
                lib.attrValues declared
              );
            in
            ''
              import datetime as dt
              import json
              import os
              import re
              import shutil
              import subprocess
              import tarfile
              import time

              DISK = "${disk.system.build.image}/${disk.image.filePath}"
              CONFIRM = ${toString confirmTimeout}
              SYSTEMS = json.loads('${builtins.unsafeDiscardStringContext (builtins.toJSON declared)}')
              PRINTED = json.loads('${builtins.toJSON files}')
              DERIVATIONS = json.loads('${builtins.toJSON derivations}')

              # What a deploy reads on the machine: the locket's files, its key, and what nix prints.
              FILES = "/persist/switching"
              KEY = f"LOCKET_KEY_FILE={FILES}/key"

              # The command of each release, whether it says that the machine may restart, why it needs the key, and
              # the error that it ends with, where the database becomes the other release's as it reads it.
              BEFORE = ("${lib.getExe (command before pkgs)}", False, "host `machine` is new", "is not of this database")
              THIS = ("${lib.getExe (command self pkgs)}", True, "so this one makes the hosts' keys again", None)

              # A disk larger than the image, as a provider's is, so the machine grows `persist`.
              os.environ["NIX_DISK_IMAGE"] = os.path.abspath("machine.qcow2")
              subprocess.run(
                  ["${nodes.machine.virtualisation.qemu.package}/bin/qemu-img", "create", "-q"]
                  + ["-f", "qcow2", "-F", "raw", "-b", DISK, os.environ["NIX_DISK_IMAGE"], "16G"],
                  check=True,
              )


              def runs(name: str) -> None:
                  """Checks that the machine runs the system `name`, and that its profile comes to name it: after a
                  boot that fell back, `nixos` sets it."""
                  t.assertEqual(machine.succeed("readlink -f /run/current-system").strip(), SYSTEMS[name])
                  profile = "readlink -f /nix/var/nix/profiles/system"
                  machine.wait_until_succeeds(f"test $({profile}) = {SYSTEMS[name]}", timeout=dt.timedelta(minutes=1))


              def entries(name: str) -> list[str]:
                  """Returns the counter in the name of each boot entry of the system `name`, oldest first,
                  which is empty once the entry is marked good."""
                  shown = machine.succeed("cd /boot/loader/entries && grep -H -e ^version -e ^options *")
                  print(shown)
                  version, options = (
                      dict(re.findall(rf"^(.+?):{key} (.*)$", shown, re.MULTILINE)) for key in ["version", "options"]
                  )
                  named = [file for file in options if f"init={SYSTEMS[name]}/init" in options[file].split()]
                  named.sort(key=lambda file: int(version[file]))
                  return [re.sub(r"^[^+]*|\.conf$", "", file) for file in named]


              def evaluate() -> None:
                  """Gives the machine what nix prints of each system, and has it hold their derivations
                  and all that those are built of, as its nix would once it has evaluated them. Its store
                  lacks the sources that they name, which only a build reads."""
                  os.mkdir("evaluated")
                  for name, printed in PRINTED.items():
                      for hosts, path in printed.items():
                          shutil.copy(path, f"evaluated/{name}-{hosts}.json")
                  left, found = list(DERIVATIONS), set()
                  while left:
                      path = left.pop()
                      if path not in found:
                          found.add(path)
                          with open(path, errors="replace") as file:
                              left += re.findall(r'"(/nix/store/[^"]+\.drv)"', file.read())
                  with tarfile.open("evaluated/derivations", "w") as archive:
                      for path in found:
                          archive.add(path)
                  # Of each, the path, what derived it, and the number of its references.
                  with open("evaluated/registration", "w") as file:
                      file.writelines(f"{path}\n\n0\n" for path in found)
                  machine.succeed("mkdir /tmp/shared && mount -t virtiofs shared /tmp/shared")
                  machine.copy_from_host("evaluated", FILES)
                  machine.succeed(f"tar -C /persist -xf {FILES}/derivations")
                  machine.succeed(f"nix-store --register-validity < {FILES}/registration")


              def deploying(name: str, hosts: str, locket: str = "locket", restarts: bool = False) -> str:
                  """Has nix print the flake with the system `name`, in a locket of `hosts`, and returns the
                  command by which `user` deploys it with the program `locket`, and agrees that the machine
                  `restarts`. Only the key makes the credential of `other`."""
                  machine.succeed(f"ln -sfn {FILES}/{name}-{hosts}.json ${evaluation}")
                  key = f"{KEY} " if hosts == "unanswered" else ""
                  losing = ' --losing "system machine"' if restarts else ""
                  return f"su - user -c '{key}{locket} -C {FILES}/locket deploy --yes{losing}'"


              def deploy(name: str, locket: str = "locket", restarts: bool = False) -> tuple[int, str]:
                  """Deploys the system `name` in a locket of the machine alone, and returns how the deploy
                  ended and what it printed."""
                  return machine.execute(f"{deploying(name, 'alone', locket, restarts)} 2>&1")


              def installs(name: str, locket: str, restarts: bool, why: str, error: str | None) -> None:
                  """Deploys the system `name` with the program `locket`, which is of another release than the
                  machine runs and cannot read its declaration. Without the key it says `why` and changes
                  nothing. With it the machine comes to run the system, though the command may end with `error`."""
                  had = "readlink -f /run/current-system; sha256sum /var/lib/locket/kernel/declarations"
                  before = machine.succeed(had)
                  ended, printed = deploy(name, locket, restarts)
                  print(printed)
                  t.assertEqual(ended, 1, printed)
                  t.assertIn(f"{why}, which takes the locket's key", printed)
                  t.assertEqual(machine.succeed(had), before)

                  ended, printed = deploy(name, f"{KEY} {locket}", restarts)
                  print(printed)
                  t.assertEqual(ended, 1 if error else 0, printed)
                  t.assertIn(error or "Finished", printed)
                  switched = f"test $(readlink -f /run/current-system) = {SYSTEMS[name]}"
                  settled = "! systemctl is-active locket-rollback.timer"
                  machine.wait_until_succeeds(f"{switched} && {settled}", timeout=dt.timedelta(minutes=3))
                  # The `nixos` of the release before does not say what it runs.
                  t.assertEqual("machine may restart: " in printed, restarts, printed)
                  runs(name)


              def stored() -> None:
                  """Checks that the database has only ever written to the storage's folder as it is mounted."""
                  t.assertNotIn("no event is taken", machine.succeed("journalctl --unit=locket"))
                  machine.succeed("mkdir -p /tmp/root && mount --bind / /tmp/root")
                  t.assertEqual(machine.succeed("find /tmp/root/srv/locket -mindepth 1; umount /tmp/root"), "")
                  machine.succeed("test -n \"$(ls -A /srv/locket)\"")


              def begin(name: str, hosts: str, restarts: bool = False) -> None:
                  """Begins a deploy of the system `name` in a locket of `hosts`. It does not end: the
                  machine reboots, or `other` never answers."""
                  command = deploying(name, hosts, restarts=restarts)
                  machine.succeed(f"{command} > /root/deploy 2>&1 &")


              def unanswered(name: str) -> None:
                  """Deploys the system `name`, which the machine runs, in a locket where nobody answers it."""
                  begin(name, "unanswered")
                  machine.wait_until_succeeds("grep 'Deployed machine' /root/deploy", timeout=dt.timedelta(minutes=2))


              def starts() -> None:
                  """Starts the machine, which is off, and waits until it serves."""
                  machine.start()
                  machine.wait_for_unit("multi-user.target")
                  machine.wait_for_unit("locket.service")


              def reboots(within: int) -> None:
                  """Waits until the machine has rebooted by itself, within so many seconds, and serves."""
                  machine.wait_for_shutdown(dt.timedelta(seconds=within))
                  starts()


              def answers() -> None:
                  """Waits until each controller answers what a deploy would change, which takes the emulated machine a
                  while after a start, and prints how long each took since the kernel's."""
                  started = machine.succeed("systemctl show --property=ActiveEnterTimestampMonotonic --value locket")
                  silent: set[str] = {"all"}
                  while silent:
                      printed = machine.execute(f"su - user -c 'locket -C {FILES}/locket diff' 2>&1")[1]
                      now = float(machine.succeed("cut -d ' ' -f 1 /proc/uptime")) - int(started) / 1e6
                      silent = set(re.findall(r"^note: (\S+ on \S+) cannot say yet .*: no answer$", printed, re.MULTILINE))
                      print(f"{now:.0f} s after the kernel's start, no answer of: {', '.join(sorted(silent)) or 'none'}")
                      t.assertLess(now, 180, printed)


              def assessment() -> str:
                  """Returns what systemd says of the counter of the entry that the machine booted."""
                  return machine.succeed("/run/current-system/systemd/lib/systemd/systemd-bless-boot status").strip()


              def stays(name: str) -> None:
                  """Checks that the machine, which has just started, runs the system `name`, and marks the
                  entry it booted good before the check of the boot would give it up."""
                  runs(name)
                  with machine.nested("waiting until the boot is marked good"):
                      deadline = time.monotonic() + CONFIRM / 2
                      while assessment() not in ["good", "clean"]:
                          t.assertLess(time.monotonic(), deadline, "the boot is not marked good")
                          time.sleep(1)
                  t.assertIn("", entries(name))


              machine.start()
              machine.wait_for_unit("multi-user.target")
              runs("first")
              evaluate()
              machine.succeed(f"mkdir {FILES}/locket && echo '{{ }}' > {FILES}/locket/locket.nix")
              deploying("first", "alone")
              machine.succeed(f"{KEY} locket -C {FILES}/locket new switching")
              machine.succeed(f"{KEY} locket -C {FILES}/locket key credential machine /root/first")
              machine.succeed(f"chown -R user {FILES}")
              machine.succeed("install -D /root/first/locket.cred /boot/loader/credentials/locket.cred")
              machine.succeed("install -D /root/first/declarations /var/lib/locket/kernel/declarations")
              machine.wait_for_unit("locket.service")

              with subtest("the release before installs this one, whose system is switched to in place"):
                  ended, printed = deploy("first")
                  t.assertEqual(ended, 0, printed)
                  before = machine.succeed("systemctl show --property=MainPID locket")
                  installs("next", *THIS)
                  t.assertEqual(entries("next"), ["+1"])
                  t.assertNotEqual(machine.succeed("systemctl show --property=MainPID locket"), before)
                  stored()

              with subtest("the release before is deployed again, and this one after it"):
                  installs("first", *BEFORE)
                  installs("next", *THIS)
                  stored()

              with subtest("a system whose activation fails is reverted"):
                  ended, printed = deploy("broken")
                  t.assertEqual(ended, 1, printed)
                  runs("next")
                  machine.fail("systemctl is-active locket-rollback.timer")
                  machine.fail("systemctl cat broken.service")

              with subtest("a host restarts into a system it switched to in place, though nobody answers"):
                  unanswered("next")
                  machine.shutdown()
                  starts()
                  stays("next")

              with subtest("a host reboots by itself out of a system in which nobody answers"):
                  # It falls back to a system that it has switched to in place, whose entry it never booted.
                  answers()
                  ended, printed = deploy("later")
                  t.assertEqual(ended, 0, printed)
                  t.assertNotIn("restart", printed)
                  runs("later")
                  t.assertEqual((entries("later"), entries("rebooted")), (["+1"], []))

                  ended, printed = deploy("rebooted")
                  t.assertEqual(ended, 1, printed)
                  t.assertIn("machine restarts: its kernel parameters change", printed)
                  begin("rebooted", "unanswered", restarts=True)
                  reboots(300)
                  runs("rebooted")
                  machine.succeed("grep locket.system=rebooted /proc/cmdline")
                  t.assertEqual((assessment(), entries("rebooted")), ("dirty", ["+0-1"]))

                  reboots(CONFIRM + 60)
                  stays("later")
                  t.assertEqual(entries("rebooted"), ["+0-1"])
                  machine.wait_until_fails("grep '\"ended\":null' /var/lib/locket/nixos/trial", timeout=dt.timedelta(minutes=1))
                  trial = json.loads(machine.succeed("cat /var/lib/locket/nixos/trial"))
                  t.assertEqual((trial["system"], trial["ended"] is None), (SYSTEMS["rebooted"], False), trial)

              with subtest("a host tries the system again in a newer deploy, and keeps it once answered"):
                  begin("rebooted", "alone", restarts=True)
                  reboots(300)
                  stays("rebooted")
                  ended, printed = deploy("rebooted")
                  t.assertEqual(ended, 0, printed)

              with subtest("a host restarts into a system it rebooted into, though nobody answers"):
                  unanswered("rebooted")
                  machine.shutdown()
                  starts()
                  stays("rebooted")
            '';
        };
      };
    };
}
