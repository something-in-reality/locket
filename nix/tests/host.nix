# A host in a machine: it switches, reboots, and returns to its previous system.
{ self, pkgs }:
let
  inherit (pkgs) lib;

  inherit
    (self.lib.mkFlake { inputs.self.outPath = "${self}/nix/tests/host"; } {
      log = {
        hosts = [ "machine" ];
        storage = "file:///var/lib/locket/log";
      };
      hosts.machine = {
        platform = pkgs.stdenv.hostPlatform.system;
        modules = [ "machine" ];
      };
    })
    nixosConfigurations
    ;
  machine =
    module: (nixosConfigurations.machine.extendModules { modules = [ module ]; }).config.system.build;

  initrd = text: { boot.initrd.systemd.contents."/etc/test".text = text; };
  # Has no address, so `locketd` does not connect.
  offline.systemd.network.networks.ethernet.address = [ "192.0.2.15/24" ];

  systems = lib.mapAttrs (name: module: (machine module).toplevel) {
    # Another secret.
    good.services.locketd.secrets."machine/token" = lib.mkForce (pkgs.writeText "token" "");
    newer.environment.etc.test.text = "newer";
    inherit offline;
    # Another initrd, as with another kernel.
    kernel = initrd "1";
    kernelLater = initrd "2";
    inhibitor.system.switch.inhibitors.test = "2";
    # The kernel panics.
    panic.boot.kernelParams = [ "rdinit=/none" ];
    # Ends in emergency mode, already in place.
    emergency.fileSystems."/data" = {
      device = "/dev/disk/by-partlabel/none";
      fsType = "ext4";
      options = [ "x-systemd.device-timeout=20s" ];
    };
  };
  first = machine (import ./host/disk.nix (lib.attrValues systems));
in
pkgs.testers.runNixOSTest {
  name = "host";
  globalTimeout = 2 * 60 * 60;

  # The virtual hardware. The machine boots from the disk of `first`.
  nodes.machine.virtualisation = {
    cores = 2;
    directBoot.enable = false;
    mountHostNixStore = false;
    useEFIBoot = true;
  };

  testScript =
    { nodes, ... }:
    # python
    ''
      import datetime as dt
      import os
      import subprocess

      systems = ${
        builtins.replaceStrings [ "{" "," "}" ] [ "{\n  " ",\n  " "\n}" ] (
          builtins.toJSON (systems // { first = first.toplevel; })
        )
      }
      boot = dt.timedelta(minutes=20)

      disk = os.path.abspath("disk.qcow2")
      os.environ["NIX_DISK_IMAGE"] = disk
      subprocess.run(
          ["${nodes.machine.virtualisation.qemu.package}/bin/qemu-img", "create", "-q", "-f", "qcow2", "-F", "raw",
           "-b", "${first.image}/disk.raw", disk],
          check=True,
      )


      def start():
          machine.start()
          machine.wait_for_unit("multi-user.target", timeout=boot)


      def reboots(times=1):
          """Waits until the machine has rebooted by itself. QEMU ends at a reboot."""
          for _ in range(times):
              machine.wait_for_shutdown(boot)
              machine.start()
          machine.wait_for_unit("multi-user.target", timeout=boot)


      def reboot():
          machine.shutdown()
          start()


      def deploy(name):
          machine.succeed(f"rm -f /var/lib/locket/status; echo {systems[name]} > /var/lib/locket/configuration; sync")


      def outcome(name, status):
          """Waits until `locket-switch` has returned the status for the system."""
          machine.wait_until_succeeds(f"grep -x '{systems[name]} {status}' /var/lib/locket/status", timeout=boot)


      def runs(name):
          machine.succeed(f"test $(readlink -f /run/current-system) = {systems[name]}")


      def booted(name):
          """Asserts that the system has started by a boot, and that its entry counts as good."""
          outcome(name, 0)
          machine.succeed(f"test $(readlink -f /run/booted-system) = {systems[name]}")
          machine.wait_until_succeeds(f"grep -l init={systems[name]}/ /boot/loader/entries/*.conf | grep -vF +", timeout=boot)


      def log_in():
          """Logs in as `locketd` connects a login, which does not need `locketd` to be connected."""
          ssh = "ssh -o StrictHostKeyChecking=no alice@unix/run/sshd.socket"
          machine.succeed(f"systemd-run --unit=session {ssh} sleep infinity")
          machine.wait_until_succeeds("loginctl list-sessions | grep alice")


      def log_out():
          """Ends the session, whose `sleep` continues."""
          machine.succeed("systemctl stop session")


      start()
      machine.succeed("nix-store --load-db < /registration")

      with subtest("switches in place, with its secrets"):
          deploy("good")
          outcome("good", 0)
          assert machine.succeed("cat /run/read").strip() in systems["good"]
          reboot()
          booted("good")

      with subtest("returns from a system without network, and does not start it again"):
          deploy("offline")
          reboots(2)
          outcome("offline", 3)
          runs("good")

      with subtest("switches again after that"):
          deploy("newer")
          outcome("newer", 0)
          reboot()
          booted("newer")

      with subtest("keeps a system that has booted before when the network is away"):
          machine.succeed("ip address flush eth0; systemctl restart locketd")
          machine.succeed("systemctl start locket-connected", timeout=boot)
          machine.fail("test -e /run/locket/connected")
          reboot()

      with subtest("returns from a kernel that panics"):
          deploy("panic")
          outcome("panic", 0)
          machine.shutdown()
          machine.start()
          reboots()
          outcome("panic", 3)
          runs("newer")

      with subtest("returns from emergency mode"):
          deploy("emergency")
          reboots(2)
          outcome("emergency", 3)
          runs("newer")

      with subtest("reboots into another kernel"):
          deploy("kernel")
          reboots()
          booted("kernel")

      with subtest("waits until nobody is logged in, and reboots into another kernel"):
          log_in()
          deploy("kernelLater")
          outcome("kernelLater", 4)
          runs("kernelLater")
          machine.sleep(30)
          machine.succeed(f"test $(readlink -f /run/booted-system) = {systems['kernel']}")
          log_out()
          reboots()
          booted("kernelLater")

      with subtest("does not switch in place with another inhibitor"):
          log_in()
          deploy("inhibitor")
          outcome("inhibitor", 4)
          runs("kernelLater")
          log_out()
          reboots()
          booted("inhibitor")
    '';
}
