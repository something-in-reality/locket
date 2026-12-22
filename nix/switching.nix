# The tests of switching on a machine that boots, `nix build .#switching`: nixpkgs' test driver runs
# the host of switching/locket.nix in QEMU, from the disk that modules/image.nix writes, with UEFI,
# systemd-boot, systemd, `locketd` and the release's components as every host has them. `operator`
# (bin/locket/examples/operator.rs), run on the machine, signs a declaration of each of `systems`,
# hands it to `locketd` and publishes it, as a deploy does.
#
# The machine differs from a host in what `test` configures, and in this:
#
# - The systems it is declared are in its disk's store, so it fetches nothing, and its builder
#   builds nothing.
# - It reaches no network. A relay runs on it, and its credential names it by its loopback address.
# - The command is not run: `operator` computes the declaration through `manifest`, from the
#   flake's `locket`, and plans, builds and copies nothing.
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
  packages = self.packages.${linux};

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

      environment.systemPackages = [ packages.switching-operator ];

      systemd.services.relay = {
        wantedBy = [ "multi-user.target" ];
        before = [ "locket.service" ];
        serviceConfig.ExecStart = "${lib.getExe packages.iroh-relay} --dev";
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
      systemd.services.relay.environment.SYSTEM = "next";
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
          hosts.switching.machine.system = {
            path = toplevel.outPath;
            derivation = toplevel.drvPath;
          };
        }
      )
    );
in
{
  perSystem =
    { pkgs, workspace, ... }:
    {
      packages =
        lib.optionalAttrs (pkgs.stdenv.hostPlatform.system == linux) {
          # The operator, with the release it computes a declaration from.
          switching-operator =
            let
              craneLib = (inputs.crane.mkLib pkgs).overrideToolchain workspace.toolchain;
              operator = craneLib.buildPackage {
                pname = "switching-operator";
                version = "0";
                inherit (workspace) src;
                cargoVendorDir = workspace.vendor;
                cargoArtifacts = workspace.deps.cli;
                env = workspace.simulationEnv;
                strictDeps = true;
                doCheck = false;
                cargoExtraArgs = "--locked -p cli --example operator";
                installPhaseCommand = "install -D target/release/examples/operator $out/bin/operator";
                doNotPostBuildInstallCargoBinaries = true;
              };
            in
            pkgs.writeShellApplication {
              name = "operator";
              runtimeEnv.LOCKET_COMPONENTS = workspace.release;
              text = ''exec ${operator}/bin/operator "$@"'';
            };
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isAarch64 {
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
                ) systems;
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


                def declare(serial: int, name: str) -> None:
                    """Declares the system `name` to the machine."""
                    machine.copy_from_host_via_shell(PRINTED[name], f"/tmp/{name}.json")
                    machine.succeed(f"operator declare {serial} /tmp/{name}.json")


                def stages(serial: int) -> list[str]:
                    """Returns each stage recorded of the switch to `serial`, once it ends."""
                    return machine.succeed(f"operator follow {serial}").splitlines()


                machine.start()
                machine.wait_for_unit("multi-user.target")
                runs(BASE)
                machine.succeed("operator install http://127.0.0.1:3340 /boot/loader/credentials/locket.cred")
                machine.wait_for_unit("locket.service")

                with subtest("a system is switched to in place, confirmed and recorded"):
                    before = machine.succeed("systemctl show --property=MainPID locket")
                    declare(1, "next")
                    t.assertEqual(stages(1), ["Fetching", "Switching", "Confirming", "Done(Ok(()))"])
                    runs(SYSTEMS["next"])
                    machine.succeed(f"grep -q init={SYSTEMS['next']}/init /boot/loader/entries/*")
                    machine.fail("systemctl is-active locket-rollback.timer")
                    t.assertNotEqual(machine.succeed("systemctl show --property=MainPID locket"), before)

                with subtest("a system whose activation fails is reverted"):
                    declare(2, "broken")
                    ended = stages(2)
                    runs(SYSTEMS["next"])
                    machine.fail("systemctl is-active locket-rollback.timer")
                    machine.fail("systemctl cat broken.service")
                    # The revert's `switch-to-configuration` resets each failed unit, and so the
                    # activation's, before `nixos` reads why it failed: the reason recorded is not
                    # `Activation` with the last lines of its output.
                    t.assertEqual(ended, ["Fetching", "Switching", "Done(Err(Unconfirmed))"])
              '';
          };
        };
    };
}
