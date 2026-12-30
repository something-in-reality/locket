# A machine that starts from the image with a credential on its EFI partition: it joins, switches to its system, and restores
# its state before its services start. Before that, its first disk changes from one file system to the disk with an empty root.
#
# `nix` prints what this file has evaluated, and `server` is the public cache, too, which has the systems.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
  locket = self.packages.${platform}.default;
  rootKey = lib.concatStringsSep " " (lib.replicate 23 "abandon" ++ [ "art" ]);

  # The outputs of a flake, by the module that `workstation` has beside `base`.
  outputs = lib.genAttrs [ "before" "after" ] (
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
    _:
    { locket, legacyPackages, ... }:
    let
      described =
        file: builtins.fromJSON (builtins.unsafeDiscardStringContext file.text) // { outputs = ""; };
      inherit (legacyPackages.${platform}) apps hosts;
    in
    pkgs.linkFarm "evaluated" (
      lib.mapAttrs (name: value: pkgs.writeText name (builtins.toJSON value)) {
        inherit locket;
        providers = { };
        apps = lib.mapAttrs (_: described) apps;
        "hosts.workstation" = described hosts.workstation;
        # The test does not switch it.
        "hosts.server" = described hosts.workstation // {
          path = "/nix/store/00000000000000000000000000000000-system";
        };
      }
    )
  ) outputs;
  nix = pkgs.writeShellScriptBin "nix" ''
    case "$*" in
      "eval --json .#"*) exec cat ~/evaluated/"''${3#.#}" ;;
      # Without arguments, it would build the default package.
      "build --no-link "*) ;;
      *) echo "error: nix $*" >&2; exit 1 ;;
    esac
  '';
  nixStore = pkgs.writeShellScriptBin "nix-store" ''
    if [ "$2" = --requisites ]; then echo "$3"; fi
  '';

  # The root key and the credentials.
  user =
    pkgs.runCommand "user"
      {
        nativeBuildInputs = [ locket ];
      }
      ''
        mkdir -p $out/locket && cd $out && touch flake.nix
        echo ${rootKey} > locket/root.key
        export HOME=$TMPDIR XDG_CONFIG_HOME=$out PATH=${nix}/bin:$PATH
        ln -s ${evaluated.before} $HOME/evaluated
        for host in server workstation; do locket key $host > $host.json; done
      '';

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
            paths =
              lib.attrValues systems
              ++ lib.concatMap (it: lib.attrValues it.legacyPackages.${platform}.apps) (lib.attrValues outputs);
          })
          ../state.nix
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
          (lib.hiPrio nix)
        ];
        systemd.services.locket = {
          wantedBy = [ "multi-user.target" ];
          serviceConfig = {
            ExecStart = "${lib.getExe' locket "locket"} host";
            LoadCredential = "locket:${user}/server.json";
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
      CREDENTIAL = "${user}/workstation.json"
      USER = "${user}"
      EVALUATED = ${builtins.toJSON evaluated}
      PATH = "${nixStore}/bin:$PATH"
      QEMU_IMG = "${nodes.workstation.virtualisation.qemu.package}/bin/qemu-img"
      MTOOLS = "${nodes.workstation.virtualisation.host.pkgs.mtools}/bin"
    ''
    + builtins.readFile ./restore/test.py;
}
