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
  # Has no address, so the daemon does not connect.
  offline.systemd.network.networks.ethernet.address = [ "192.0.2.15/24" ];

  systems = lib.mapAttrs (name: module: (machine module).toplevel) {
    # Another secret.
    good.services.locket.secrets."machine/token" = lib.mkForce (pkgs.writeText "token" "");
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
  first = machine {
    imports = [ (import ./disk.nix (lib.attrValues systems)) ];
    image.repart.partitions.esp.contents."/loader/credentials/locket-host.cred".source =
      pkgs.writeText "credential" "";
  };
in
lib.mapAttrs'
  (name: script: {
    name = "host-${name}";
    value = pkgs.testers.runNixOSTest {
      name = "host-${name}";
      # The virtual hardware. The machine boots from the disk of `first`.
      nodes.machine.virtualisation = {
        cores = 2;
        directBoot.enable = false;
        mountHostNixStore = false;
        useEFIBoot = true;
      };
      testScript =
        { nodes, ... }:
        ''
          qemu_img = "${nodes.machine.virtualisation.qemu.package}/bin/qemu-img"
          disk = "${first.image}/disk.raw"
          systems = ${builtins.toJSON (systems // { first = first.toplevel; })}
          ${builtins.readFile ./host/common.py}
          ${script}
        '';
    };
  })
  {
    switch = ''
      with subtest("switches in place, with its secrets"):
          deploy("good")
          outcome("good", 0)
          assert machine.succeed("cat /run/read").strip() in systems["good"]
          reboot()
          booted("good")

      with subtest("keeps a system that has booted before when the network is away"):
          machine.succeed("ip address flush eth0; systemctl restart locket")
          machine.succeed("systemctl start locket-connected", timeout=boot)
          machine.fail("test -e /run/locket/connected")
          reboot()
    '';
    offline = ''
      with subtest("returns from a system without network, and does not start it again"):
          deploy("offline")
          reboots(2)
          outcome("offline", 3)
          runs("first")

      with subtest("switches again after that"):
          deploy("newer")
          outcome("newer", 0)
          reboot()
          booted("newer")
    '';
    broken = ''
      with subtest("returns from a kernel that panics"):
          deploy("panic")
          outcome("panic", 0)
          machine.shutdown()
          machine.start()
          reboots()
          outcome("panic", 3)
          runs("first")

      with subtest("returns from emergency mode"):
          deploy("emergency")
          reboots(2)
          outcome("emergency", 3)
          runs("first")
    '';
    reboot = ''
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
