# A machine that starts from the image with a credential on its EFI partition: it joins, switches to its system, and restores
# its state before its services start. Before that, its first disk changes from one file system to the disk with an empty root.
#
# The flake returns what this file has evaluated, and `server` is the public cache, too, which has the systems.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
  locket = self.packages.${platform}.default;
  rootKey = lib.concatStringsSep " " (lib.replicate 23 "abandon" ++ [ "art" ]);

  # The outputs of a flake, by the module that `workstation` has beside `base`.
  outputs = lib.genAttrs [ "before" "after" "more" ] (
    version:
    self.lib.mkFlake
      {
        inputs = {
          self.outPath = "${self}/nix/tests/restore";
          locket = self;
        };
      }
      {
        log = {
          hosts = [ "server" ];
          storage = "file:///var/lib/locket/log";
        };
        hosts.server.platform = platform;
        hosts.workstation = {
          inherit platform;
          users = [ "alice" ];
          modules = [
            "base"
            version
          ];
        };
      }
  );
  systems = lib.mapAttrs (
    _: it: it.nixosConfigurations.workstation.config.system.build.toplevel
  ) outputs;

  evaluated = lib.mapAttrs (
    _: it:
    import ./evaluated.nix {
      inherit pkgs;
      # The test does not switch `server`.
      outputs = it // {
        legacyPackages.${platform} = {
          inherit (it.legacyPackages.${platform}) apps providers;
          hosts = it.legacyPackages.${platform}.hosts // {
            server = it.legacyPackages.${platform}.hosts.workstation // {
              path = pkgs.writeText "system" "";
            };
          };
        };
      };
    }
  ) outputs;

  image = import ./image.nix { inherit self pkgs; };
in
pkgs.testers.runNixOSTest {
  name = "restore";
  globalTimeout = 90 * 60;
  nodes = {
    server =
      { pkgs, ... }:
      {
        imports = [
          (import ./internet.nix {
            inherit (image) certificates;
            paths = lib.attrValues systems ++ lib.attrValues evaluated;
          })
          ../state.nix
          ./commands.nix
        ];
        virtualisation.memorySize = 1536;
        # mDNS takes the default route.
        networking.defaultGateway = {
          address = "192.168.1.254";
          interface = "eth1";
        };
        systemd.timers.restic-backups-state.enable = false;
        environment.systemPackages = [
          locket
          pkgs.git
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
      };
    workstation.virtualisation = {
      cores = 2;
      directBoot.enable = false;
      memorySize = 1536;
      mountHostNixStore = false;
      useEFIBoot = true;
      # The only network is that of `server`.
      qemu.networkingOptions = lib.mkForce [ ];
    };
  };
  testScript =
    { nodes, ... }:
    ''
      import datetime as dt
      import subprocess

      IMAGE = "${image.disk}"
      ROOT_KEY = "${rootKey}"
      EVALUATED = ${builtins.toJSON evaluated}
      QEMU_IMG = "${nodes.workstation.virtualisation.qemu.package}/bin/qemu-img"
      MTOOLS = "${nodes.workstation.virtualisation.host.pkgs.mtools}/bin"
    ''
    + builtins.readFile ./restore/test.py;
}
