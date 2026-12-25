# The tests of switching on a machine that boots, `nix build .#switching`: nixpkgs' test driver runs
# the host of switching/locket.nix in QEMU, from the disk that modules/image.nix writes, with UEFI,
# systemd-boot, systemd, `locketd` and its components as every host has them. Its first files
# are those of `locket key credential`, and a user of it deploys each of `systems`, without the locket's
# key but where a host joins.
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
#
# Nothing here depends on the machine's speed. Where nobody answers a system, the test doesn't wait for its time to
# end: it kills `locket-trial`, which then goes back, or the check of the boot.
#
# It is a package and no check, so neither the gate nor `nix flake check` runs it: QEMU needs
# hardware virtualization, and the machine's systems and its disk an aarch64-linux builder. A Mac
# with nix's feature `apple-virt` runs it once they are in its store.
{ self, inputs, ... }:
let
  inherit (inputs.nixpkgs) lib;

  linux = "aarch64-linux";

  # The file of the machine that has what its command's nix prints.
  evaluation = "/etc/printed.json";

  outputs = self.lib.outputs { self = ./switching; };
  inherit (outputs.nixosConfigurations) machine;

  # What each system of the machine has beside a host's.
  test =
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
      boot.kernelParams = lib.mkForce (lib.remove "console=hvc0" machine.config.boot.kernelParams);

      # The command, whose nix evaluates nothing.
      environment.systemPackages = [
        (lib.hiPrio (
          pkgs.writeShellApplication {
            name = "locket";
            runtimeInputs = [ (pkgs.writeShellScriptBin "nix" "echo ${evaluation}") ];
            text = ''exec ${lib.getExe self.packages.${linux}.default} "$@"'';
          }
        ))
      ];

      # An emulated machine beside other work takes minutes for its devices, one of which the driver talks to it by, and
      # for a new `locketd` to compile its components, before which no host answers.
      systemd.settings.Manager.DefaultDeviceTimeoutSec = lib.mkForce 3600;
      boot.initrd.systemd.settings.Manager.DefaultDeviceTimeoutSec = lib.mkForce 3600;
      locket.components.nixos.settings.confirm-timeout = lib.mkForce "3600";

      systemd.services.beside = {
        wantedBy = [ "multi-user.target" ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = lib.getExe' pkgs.coreutils "true";
        };
      };
    };

  # The machine's system, with `module`.
  system =
    module:
    (machine.extendModules {
      modules = [
        test
        module
      ];
    }).config;

  # Changes a unit, and `locketd`'s own, so the activation restarts it.
  next = {
    systemd.services.beside.environment.SYSTEM = "next";
    systemd.services.locket.environment.SYSTEM = "next";
  };

  # The configurations of the systems the machine is declared, by name.
  systems = lib.mapAttrs (_: system) {
    inherit next;
    # Differs from `next` in its `nixos` alone.
    successor = {
      imports = [ next ];
      locket.components.nixos.settings.system = "successor";
    };
    # The same, but there is no memory in which its `nixos` starts.
    silent = {
      imports = [ next ];
      locket.components.nixos.memory = lib.mkForce "64 KiB";
    };
    # Changes the unit again.
    later.systemd.services.beside.environment.SYSTEM = "later";
    # Its `locketd` ends at once.
    gone =
      { pkgs, ... }:
      {
        imports = [ next ];
        systemd.services.locket.serviceConfig.ExecStart = lib.mkForce (lib.getExe' pkgs.coreutils "false");
      };
    # Has another `nixos`, and a unit that does not start, so its activation fails.
    broken =
      { pkgs, ... }:
      {
        imports = [ next ];
        locket.components.nixos.settings.system = "broken";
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
  disk = system {
    imports = [ ./modules/image.nix ];
    image.repart.compression.enable = lib.mkForce false;
    system.extraDependencies = map (config: config.system.build.toplevel) (lib.attrValues systems);
  };

  # What the command reads of the flake, with the machine's system of the configuration `config`: with the machine
  # alone, and with the host `other`.
  printed =
    config:
    let
      evaluated = outputs.legacyPackages.${linux}.printed.value;
      inherit (config.system.build) toplevel;
      host = evaluated.hosts.machine // {
        system = {
          path = toplevel.outPath;
          derivation = toplevel.drvPath;
        };
        boots = import ./boots.nix { inherit config lib; };
        components = lib.mapAttrs (_: component: component.file.outPath) config.locket.components;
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
          globalTimeout = 4 * 3600;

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
                lib.mapAttrs (hosts: json: "${pkgs.writeText "${name}-${hosts}.json" json}") (printed config)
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
              import shlex
              import shutil
              import subprocess
              import tarfile
              import time

              DISK = "${disk.system.build.image}/${disk.image.filePath}"
              SYSTEMS = json.loads('${builtins.unsafeDiscardStringContext (builtins.toJSON declared)}')
              PRINTED = json.loads('${builtins.toJSON files}')
              DERIVATIONS = json.loads('${builtins.toJSON derivations}')

              # What a deploy reads on the machine: the locket's files, its key, and what nix prints.
              FILES = "/persist/switching"
              KEY = f"LOCKET_KEY_FILE={FILES}/key"

              # The longest that an emulated machine takes to start, or to go off.
              BOOT = dt.timedelta(hours=1)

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
                  machine.wait_until_succeeds(f"test $({profile}) = {SYSTEMS[name]}")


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


              def deploying(name: str, hosts: str, restarts: bool = False) -> str:
                  """Has nix print the flake with the system `name`, in a locket of `hosts`, and returns the
                  command by which `user` deploys it, and agrees that the machine `restarts`. Only the key makes the
                  credential of `other`."""
                  machine.succeed(f"ln -sfn {FILES}/{name}-{hosts}.json ${evaluation}")
                  key = f"{KEY} " if hosts == "unanswered" else ""
                  losing = ' --losing "system machine"' if restarts else ""
                  return f"su - user -c '{key}locket -C {FILES}/locket deploy --yes{losing}'"


              def deploy(name: str) -> tuple[int, str]:
                  """Deploys the system `name` in a locket of the machine alone, and returns how the deploy
                  ended and what it printed."""
                  return machine.execute(f"{deploying(name, 'alone')} 2>&1")


              def stored() -> None:
                  """Checks that the database has only ever written to the storage's folder as it is mounted."""
                  t.assertNotIn("no event is taken", machine.succeed("journalctl --unit=locket"))
                  machine.succeed("mkdir -p /tmp/root && mount --bind / /tmp/root")
                  t.assertEqual(machine.succeed("find /tmp/root/srv/locket -mindepth 1; umount /tmp/root"), "")
                  machine.succeed("test -n \"$(ls -A /srv/locket)\"")


              def begin(name: str, hosts: str, restarts: bool = False) -> None:
                  """Begins a deploy of the system `name` in a locket of `hosts`. It does not end: the
                  machine reboots, or `other` never answers."""
                  command = deploying(name, hosts, restarts)
                  machine.succeed(f"{command} > /root/deploy 2>&1 &")


              def unanswered(name: str) -> None:
                  """Deploys the system `name`, which the machine runs, in a locket where nobody answers it."""
                  begin(name, "unanswered")
                  machine.wait_until_succeeds("grep 'Deployed machine' /root/deploy")


              def starts() -> None:
                  """Starts the machine, which is off, and waits until it serves."""
                  machine.start()
                  machine.wait_for_unit("multi-user.target", timeout=BOOT)
                  machine.wait_for_unit("locket.service")


              def reboots() -> None:
                  """Waits until the machine has rebooted by itself, and serves."""
                  machine.wait_for_shutdown(BOOT)
                  starts()


              def answers() -> None:
                  """Waits until each controller answers what a deploy would change, which takes the emulated machine a
                  while after a start, and prints how long each took since the kernel's."""
                  started = machine.succeed("systemctl show --property=ActiveEnterTimestampMonotonic --value locket")
                  silent: set[str] = {"all"}
                  while silent:
                      printed = machine.execute(f"su - user -c 'locket -C {FILES}/locket diff' 2>&1")[1]
                      now = float(machine.succeed("cut -d ' ' -f 1 /proc/uptime")) - int(started) / 1e6
                      silent = set(re.findall(r"^warning: (\S+ on \S+) cannot say yet .*: no answer$", printed, re.MULTILINE))
                      print(f"{now:.0f} s after the kernel's start, no answer of: {', '.join(sorted(silent)) or 'none'}")


              def assessment() -> str:
                  """Returns what systemd says of the counter of the entry that the machine booted."""
                  return machine.succeed("/run/current-system/systemd/lib/systemd/systemd-bless-boot status").strip()


              def stays(name: str) -> None:
                  """Checks that the machine, which has just started, runs the system `name`, and marks the
                  entry it booted good. A machine whose check of the boot gives it up goes off instead."""
                  runs(name)
                  with machine.nested("waiting until the boot is marked good"):
                      while assessment() not in ["good", "clean"]:
                          time.sleep(1)
                  t.assertIn("", entries(name))


              def tried(name: str, stage: str) -> str | None:
                  """Waits until the switch to the system `name` is at `stage`, and returns what is said of that."""
                  with machine.nested(f"waiting until the switch to `{name}` is at `{stage}`"):
                      while True:
                          trial = json.loads(machine.execute("cat /var/lib/locket/nixos/switch")[1] or "{}")
                          now = trial.get("stage")
                          if trial.get("system") == SYSTEMS[name] and stage in ([now] if isinstance(now, str) else now):
                              return None if isinstance(now, str) else now[stage]
                          time.sleep(1)


              def killed(name: str) -> None:
                  """Kills `locket-trial` as the system `name` waits for another host's answer."""
                  tried(name, "waiting")
                  machine.succeed("systemctl kill --kill-whom=main --signal=KILL locket-trial.service")


              def given_up(name: str) -> str:
                  """Waits until the machine has given up the system `name`, and returns why."""
                  why = tried(name, "ended")
                  assert why is not None, f"the machine keeps `{name}`"
                  return why


              def held(name: str) -> None:
                  """Has a unit take the lock of `switch-to-configuration` as the activation of the system `name` ends,
                  and keep it until what installs the boot entry has waited for it for three seconds."""
                  waits = "pgrep -f 'switch-to-configuration.loc[k] true$'"
                  keeps = f"until {waits}; do sleep 0.1; done; sleep 3; touch /run/waited"
                  activates = f"until [ $(readlink -f /run/current-system) = {SYSTEMS[name]} ]; do sleep 0.1; done"
                  takes = f"flock /run/nixos/switch-to-configuration.lock bash -c {shlex.quote(keeps)}"
                  script = shlex.quote(f"{activates}; {takes}")
                  machine.succeed(f'systemd-run --unit=holds --setenv=PATH="$PATH" bash -c {script}')


              def kernel() -> str:
                  """Returns what tells a start of `locketd`, and of a service beside it, from another."""
                  return machine.succeed("systemctl show --property=InvocationID locket beside")


              machine.start()
              machine.wait_for_unit("basic.target", timeout=BOOT)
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
              # A new host has no login until its storage has answered, which has no backup of it.
              machine.wait_for_unit("multi-user.target", timeout=BOOT)
              machine.fail("test -e /var/lib/locket-restore/new")

              with subtest("a system is switched to in place, and `locketd` starts again"):
                  before = kernel()
                  ended, printed = deploy("next")
                  t.assertEqual(ended, 0, printed)
                  runs("next")
                  t.assertEqual(entries("next"), ["+1"])
                  t.assertNotEqual(kernel(), before)
                  stored()

              with subtest("a system in which components alone change restarts nothing, and its own `nixos` keeps it"):
                  before, began = kernel(), time.monotonic()
                  ended, printed = deploy("successor")
                  t.assertEqual(ended, 0, printed)
                  print(f"the deploy took {time.monotonic() - began:.1f} s")
                  runs("successor")
                  t.assertEqual(kernel(), before)

              with subtest("a system whose own `nixos` does not start is reverted"):
                  begin("silent", "alone")
                  machine.wait_until_succeeds("grep '`nixos` on machine is started again' /root/deploy")
                  t.assertEqual(machine.succeed("readlink -f /run/current-system").strip(), SYSTEMS["silent"])
                  profile = machine.succeed("readlink -f /nix/var/nix/profiles/system").strip()
                  t.assertEqual(profile, SYSTEMS["successor"])
                  killed("silent")
                  t.assertIn("host restarted while it switched", given_up("silent"))
                  runs("successor")
                  t.assertEqual(kernel(), before)

              with subtest("a system whose `locketd` does not start is reverted, and the one before goes on"):
                  begin("gone", "alone")
                  t.assertIn("activation failed", given_up("gone"))
                  machine.wait_for_unit("locket.service")
                  runs("successor")

              with subtest("a system whose activation fails is reverted, and its components with it"):
                  before = kernel()
                  ended, printed = deploy("broken")
                  t.assertEqual(ended, 1, printed)
                  runs("successor")
                  # The deploy ends once the host runs the version of each component that the system has.
                  ended, printed = deploy("successor")
                  t.assertEqual(ended, 0, printed)
                  t.assertEqual(kernel(), before)
                  machine.fail("systemctl is-active locket-trial.service")
                  machine.fail("systemctl cat broken.service")

              with subtest("a system is kept once somebody else's activation has ended"):
                  held("next")
                  ended, printed = deploy("next")
                  t.assertEqual(ended, 0, printed)
                  machine.succeed("test -e /run/waited")
                  runs("next")
                  ended, printed = deploy("successor")
                  t.assertEqual(ended, 0, printed)

              with subtest("a host restarts into a system it switched to in place, though nobody answers"):
                  unanswered("successor")
                  machine.shutdown()
                  starts()
                  stays("successor")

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
                  reboots()
                  runs("rebooted")
                  machine.succeed("grep locket.system=rebooted /proc/cmdline")
                  t.assertEqual((assessment(), entries("rebooted")), ("dirty", ["+0-1"]))

                  machine.succeed("systemctl kill --signal=KILL locket-boot-check.service")
                  reboots()
                  stays("later")
                  t.assertEqual(entries("rebooted"), ["+0-1"])
                  t.assertIn("host restarted while it switched", given_up("rebooted"))

              with subtest("a host tries the system again in a newer deploy, and keeps it once answered"):
                  begin("rebooted", "alone", restarts=True)
                  reboots()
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
