# The cluster test, in NixOS's test framework: `belmont` on `deployer` forms the cluster that
# tests/cluster/infra declares out of two guests booted from belmont's own images, and
# cluster.py holds its checkpoints in order.
#
# The test's network is one LAN with no route out, and it models what a cluster reaches outside
# itself: `relay` runs iroh's relay server, which the declaration names, so every endpoint finds
# the others through it and then connects directly, as hosts do through a relay on the internet;
# `cache` is the binary cache the builder substitutes from, as cache.nixos.org is; and `relay`
# leases the hosts their addresses, as a LAN's router does. The hosts keep NixOS's firewall.
#
# `deployer` evaluates with no network: its store holds the sources of nixpkgs, of belmont and of
# belmont's flake inputs, and the declaration names nixpkgs by that store path. Its store also
# holds `a`'s image and the base image, composed here from the configurations build renders of
# the test's cluster (tests/cluster/configuration, held to Rust's rendering by build's tests), so
# `belmont build` stamps them and builds nothing.
{
  self,
  inputs,
  pkgs,
  belmont,
}:
let
  inherit (pkgs) lib;
  directory = ../../tests/cluster;

  # The known-answer root seed of identity's fixture, under which the committed secrets are
  # sealed.
  seed = pkgs.writeText "seed" "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

  # The test's infra directory: the committed one, naming nixpkgs by the store path of belmont's
  # own nixpkgs input, which `belmont` resolves and nix reads with no network.
  infra = pkgs.runCommand "infra" { } ''
    cp -r ${directory + "/infra"} $out
    chmod -R u+w $out
    substituteInPlace $out/clusters/test/cluster.toml \
      --replace-fail 'github:NixOS/nixpkgs/nixos-unstable' 'path:${inputs.nixpkgs.outPath}'
  '';

  # What `name`'s committed configuration composes over the committed infra directory, with
  # belmont's nixpkgs input as its pin: the system `belmont` evaluates in the test.
  build =
    name:
    (self.lib.compose (
      lib.importTOML (directory + "/configuration/${name}.toml")
      // {
        nixpkgs = {
          type = "path";
          path = builtins.unsafeDiscardStringContext inputs.nixpkgs.outPath;
          inherit (inputs.nixpkgs) narHash;
        };
      }
    ) (directory + "/infra")).config.system.build;

  # What the cache serves: what nixpkgs builds of the inputs a builder takes to build a NixOS
  # system's own derivations beyond a running system's closure, listed as nixpkgs' installer
  # test lists its own; the converter that renders a TOML file; and `hello`, which the test adds
  # to a host. A builder that misses one builds it from source, which the test's network
  # refuses.
  substitutes = with pkgs; [
    desktop-file-utils
    dieHook
    findXMLCatalogs
    getconf
    hello
    kmod.dev
    libcap-text-verifier
    libxslt.bin
    lndir
    makeShellWrapper
    mdadm
    stdenvNoCC
    system-sendmail
    texinfo
    ((formats.toml { }).generate "toml" { }).inputDerivation
  ];

  # A host of the cluster: a guest that boots the disk `belmont build` wrote for it, from UEFI
  # firmware, with its own store and one interface, on the LAN. Nothing of the node's own NixOS
  # configuration reaches the guest.
  host = memory: cores: {
    virtualisation = {
      useEFIBoot = true;
      directBoot.enable = false;
      mountHostNixStore = false;
      memorySize = memory;
      inherit cores;
      qemu.networkingOptions = lib.mkForce [ ];
    };
  };
in
pkgs.testers.runNixOSTest {
  name = "cluster";

  nodes = {
    a = host 4096 4;
    b = host 2048 2;

    # The cluster's relay, as a host of the internet runs it: iroh's relay server from nixpkgs,
    # over plain HTTP. It also leases the LAN's hosts their addresses, with no router and no name
    # server.
    relay = {
      systemd.services.iroh-relay = {
        description = "iroh's relay server";
        wantedBy = [ "multi-user.target" ];
        serviceConfig = {
          ExecStart = "${lib.getExe pkgs.iroh-relay} --dev";
          DynamicUser = true;
        };
      };
      services.dnsmasq = {
        enable = true;
        resolveLocalQueries = false;
        settings = {
          port = 0;
          interface = "eth1";
          dhcp-range = "192.168.1.100,192.168.1.200";
          dhcp-option = [
            "option:router"
            "option:dns-server"
          ];
        };
      };
      networking.firewall.allowedTCPPorts = [ 3340 ];
      networking.firewall.allowedUDPPorts = [ 67 ];
    };

    # The binary cache, in place of cache.nixos.org: what nixpkgs builds of a NixOS system's
    # build inputs, which a builder substitutes when it builds a host's system.
    cache = {
      nix.enable = true;
      services.nix-serve = {
        enable = true;
        openFirewall = true;
      };
      virtualisation.additionalPaths = substitutes;
    };

    # The machine `belmont` runs on: nix with no substituter, the sources its evaluation reads,
    # and the two images `belmont build` stamps.
    deployer = {
      virtualisation = {
        memorySize = 4096;
        cores = 4;
        additionalPaths = [
          (build "a").image
          (build "base").image
        ]
        ++ map (input: input.outPath) (lib.attrValues (lib.removeAttrs inputs [ "self" ]))
        ++ [ self.outPath ];
      };
      nix.enable = true;
      nix.settings = {
        substituters = lib.mkForce [ ];
        experimental-features = [
          "nix-command"
          "flakes"
        ];
      };
      environment.systemPackages = [ belmont ];
    };
  };

  testScript =
    { nodes, ... }:
    let
      declared = lib.importTOML (directory + "/infra/clusters/test/cluster.toml");
      substituter = builtins.readFile (directory + "/infra/settings/substituter/default.nix");
    in
    assert declared.cluster.relay == "http://${nodes.relay.networking.primaryIPAddress}:3340";
    assert lib.hasInfix "http://${nodes.cache.networking.primaryIPAddress}:5000" substituter;
    ''
      INFRA = "${infra}"
      COMMITTED = "${directory + "/infra"}"
      SEED = "${seed}"
      QEMU_IMG = "${nodes.a.virtualisation.qemu.package}/bin/qemu-img"
    ''
    + builtins.readFile ./cluster.py;
}
