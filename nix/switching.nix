# The tests of switching on a machine that boots, `nix build .#switching`: nixpkgs' test driver runs
# the host of switching/locket.nix in QEMU, from the disk that modules/image.nix writes, with UEFI,
# systemd-boot, systemd, `locketd` and the release's components as every host has them. Its first files
# are those of `locket key credential`, and a user of it, who has no key, deploys each of `systems`.
#
# The machine differs from a host in what `test` configures, and in this:
#
# - The systems it is declared are in its disk's store, so it fetches nothing, and its builder
#   builds nothing.
# - It reaches no network.
# - Its command's `nix` evaluates nothing: it answers with what the driver evaluated of the flake.
#
# It is a package and no check, so neither the gate nor `nix flake check` runs it: QEMU needs
# hardware virtualization, and the machine's systems and its disk an aarch64-linux builder. A Mac
# with nix's feature `apple-virt` runs it once they are in its store.
{ self, inputs, ... }:
let
  inherit (inputs.nixpkgs) lib;

  linux = "aarch64-linux";
  locket = self.lib.outputs { self = ./switching; };
  machine = locket.nixosConfigurations.machine;

  # The file of the machine that has what its command's nix prints.
  evaluation = "/etc/printed.json";

  # The command, whose nix evaluates nothing.
  command =
    pkgs:
    pkgs.writeShellApplication {
      name = "locket";
      runtimeInputs = [ (pkgs.writeShellScriptBin "nix" "exec cat ${evaluation}") ];
      text = ''exec ${lib.getExe self.packages.${linux}.default} "$@"'';
    };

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

      environment.systemPackages = [ (lib.hiPrio (command pkgs)) ];

      systemd.services.beside = {
        wantedBy = [ "multi-user.target" ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = lib.getExe' pkgs.coreutils "true";
        };
      };
    };

  # The machine's system with `module`.
  system =
    module:
    machine.extendModules {
      modules = [
        test
        module
      ];
    };

  # The systems the machine is declared, by name.
  systems = lib.mapAttrs (_: module: (system module).config.system.build.toplevel) {
    # Changes a unit, and `locketd`'s own, so the activation restarts it.
    next = {
      systemd.services.beside.environment.SYSTEM = "next";
      systemd.services.locket.environment.SYSTEM = "next";
    };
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
  };

  # The disk, with the system the machine first boots, and the others in its store.
  disk =
    (system {
      imports = [ ./modules/image.nix ];
      image.repart.compression.enable = lib.mkForce false;
      system.extraDependencies = lib.attrValues systems;
    }).config;

  # The flake's `locket` with the machine's system `toplevel`, as the command reads it.
  printed =
    toplevel:
    builtins.unsafeDiscardStringContext (
      builtins.toJSON (
        lib.recursiveUpdate locket.locket {
          hosts.machine.system = {
            path = toplevel.outPath;
            derivation = toplevel.drvPath;
          };
        }
      )
    );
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
              files = lib.mapAttrs (
                name: toplevel: "${pkgs.writeText "${name}.json" (printed toplevel)}"
              ) (systems // { first = disk.system.build.toplevel; });
            in
            ''
              import json
              import os
              import subprocess

              DISK = "${disk.system.build.image}/${disk.image.filePath}"
              BASE = "${builtins.unsafeDiscardStringContext disk.system.build.toplevel.outPath}"
              SYSTEMS = json.loads('${builtins.unsafeDiscardStringContext (builtins.toJSON systems)}')
              PRINTED = json.loads('${builtins.toJSON files}')

              # A disk larger than the image, as a provider's is, so the machine grows `persist`.
              os.environ["NIX_DISK_IMAGE"] = os.path.abspath("machine.qcow2")
              subprocess.run(
                  ["${nodes.machine.virtualisation.qemu.package}/bin/qemu-img", "create", "-q"]
                  + ["-f", "qcow2", "-F", "raw", "-b", DISK, os.environ["NIX_DISK_IMAGE"], "16G"],
                  check=True,
              )


              def runs(system: str) -> None:
                  """Checks that the machine runs `system`, and that its profile names it."""
                  for link in ["/run/current-system", "/nix/var/nix/profiles/system"]:
                      t.assertEqual(machine.succeed(f"readlink -f {link}").strip(), system, link)


              def evaluated(name: str) -> None:
                  """Has the machine's nix print the flake with the system `name`."""
                  machine.copy_from_host_via_shell(PRINTED[name], "${evaluation}")


              def deploy(name: str) -> tuple[int, str]:
                  """Deploys the system `name` as alice, and returns how it ended and what it printed."""
                  evaluated(name)
                  return machine.execute("su - alice -c 'locket -C /etc/switching deploy --yes' 2>&1")


              machine.start()
              machine.wait_for_unit("multi-user.target")
              runs(BASE)
              evaluated("first")
              machine.succeed("mkdir /etc/switching && echo '{ }' > /etc/switching/locket.nix")
              machine.succeed("locket -C /etc/switching new switching")
              machine.succeed("locket -C /etc/switching key credential machine /root/first")
              machine.succeed("install -D /root/first/locket.cred /boot/loader/credentials/locket.cred")
              machine.succeed("install -D /root/first/declarations /var/lib/locket/kernel/declarations")
              machine.wait_for_unit("locket.service")

              with subtest("a system is switched to in place, confirmed and recorded"):
                  before = machine.succeed("systemctl show --property=MainPID locket")
                  ended, printed = deploy("next")
                  t.assertEqual(ended, 0, printed)
                  runs(SYSTEMS["next"])
                  machine.succeed(f"grep -q init={SYSTEMS['next']}/init /boot/loader/entries/*")
                  machine.fail("systemctl is-active locket-rollback.timer")
                  t.assertNotEqual(machine.succeed("systemctl show --property=MainPID locket"), before)

              with subtest("a system whose activation fails is reverted"):
                  ended, printed = deploy("broken")
                  t.assertEqual(ended, 1, printed)
                  runs(SYSTEMS["next"])
                  machine.fail("systemctl is-active locket-rollback.timer")
                  machine.fail("systemctl cat broken.service")
            '';
        };
      };
    };
}
