# The cluster test, in NixOS's test framework: `belmont` on `deployer` forms the cluster that
# tests/cluster/infrastructure declares out of two guests booted from belmont's own images, and
# cluster.py holds its checkpoints in order.
#
# The test's network is one LAN with no route out, and it models what a cluster reaches outside
# itself: `relay` runs iroh's relay server, which the declaration names, so every endpoint finds
# the others through it and then connects directly; `cache` is the binary cache the builder
# substitutes from, as cache.nixos.org is; and `relay` leases the hosts their addresses, as a
# LAN's router does. The hosts keep NixOS's firewall, and `belmont` runs as an ordinary user.
#
# `deployer` evaluates with no network: its store holds the sources of nixpkgs, of belmont and of
# belmont's flake inputs, and the declaration names nixpkgs by that store path. Its store also
# holds `a`'s image and the base image, composed here from the configurations build renders of
# the test's cluster (tests/cluster/configuration, held to Rust's rendering by build's tests), so
# `belmont build` stamps them and builds nothing.
#
# What the test leaves out of the model:
# - NAT between hosts. Every endpoint is on one LAN, so each connection moves to a direct path,
#   none stays on the relay, and no host needs the relay's QUIC address discovery.
# - TLS to the relay. The relay serves plain HTTP at an address, where a cluster's relay is an
#   `https` URL of a name, under a certificate of a public authority.
# - n0's relays and lookup, which a cluster that declares no relay uses, and the public cache.
# - `belmont build` building an image, and a belmont fetched by its revision: the test's cluster
#   names belmont's source by its store path.
#
# `emulated` runs every guest under QEMU's software emulation whatever the machine offers: nested
# KVM in a virtual machine can boot a guest slower than emulation does, and the driver gives a
# guest five minutes.
{
  self,
  inputs,
  pkgs,
  belmont,
  emulated ? false,
}:
let
  inherit (pkgs) lib;
  inherit (pkgs.stdenv.hostPlatform) system;
  directory = ../../tests/cluster;

  # The known-answer root seed of identity's fixture, under which the committed secrets are
  # sealed.
  seed = pkgs.writeText "seed" "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

  # The test's declaration: the committed one, with the hosts of the test's system, and nixpkgs
  # and belmont named by the store paths of belmont's own nixpkgs input and source, which nix reads
  # with no network, and each state version nixpkgs' release.
  infrastructure = pkgs.runCommand "infrastructure" { } ''
    cp -r ${directory + "/infrastructure"} $out
    chmod -R u+w $out
    substituteInPlace $out/clusters/test.toml \
      --replace-fail 'system = "x86_64-linux"' 'system = "${system}"' \
      --replace-fail 'github:NixOS/nixpkgs/nixos-unstable' 'path:${inputs.nixpkgs.outPath}' \
      --replace-fail 'github:something-in-reality/belmont' 'path:${self.outPath}' \
      --replace-fail 'state-version = "26.11"' 'state-version = "${inputs.nixpkgs.lib.trivial.release}"'
  '';

  # The cluster's flake inputs as belmont reads them: belmont's own source and its nixpkgs, each
  # as the flake of the store path belmont pins it to, which names no revision, with the NAR hash
  # the cluster's lock gives it, which a system links as the input's revision.
  clusterInputs =
    lib.mapAttrs
      (
        _: input:
        builtins.getFlake "path:${builtins.unsafeDiscardStringContext input.outPath}?narHash=${lib.escapeURL input.narHash}"
        // {
          inherit (input) narHash;
        }
      )
      {
        inherit (inputs) nixpkgs;
        belmont = self;
      };

  # What `name`'s committed configuration composes over the committed declaration, on the test's
  # system, with belmont's nixpkgs input as the cluster's and its release as the state version,
  # which the test's `belmont` states for each host: the system `belmont` evaluates in
  # the test.
  build =
    name:
    (clusterInputs.belmont.lib.compose (
      lib.importTOML (directory + "/configuration/${name}.toml")
      // {
        platform = system;
        state-version = inputs.nixpkgs.lib.trivial.release;
      }
    ) (directory + "/infrastructure") clusterInputs).config.system.build;

  # What the cache serves: what nixpkgs builds of the inputs a builder takes to build a NixOS
  # system's own derivations beyond a running system's closure, listed as nixpkgs' installer
  # test lists its own; the converter that renders a TOML file; what checks hjem's unit scripts
  # and its manifest; and `hello`, which the test adds to a host. A builder that misses one builds
  # it from source, which the test's network refuses.
  substitutes = with pkgs; [
    cue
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
    shellcheck-minimal
    stdenvNoCC
    system-sendmail
    texinfo
    ((formats.toml { }).generate "toml" { }).inputDerivation
  ];

  # A NixOS host: a guest that boots the disk `belmont build` wrote for it, from UEFI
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

  # Emulated, the whole test outlasts the driver's hour.
  globalTimeout = if emulated then 8 * 3600 else 3600;

  # Without KVM, QEMU emulates aarch64's pointer authentication in software, which slows the
  # guests past the driver's five minutes to boot; the guests run with it off. `-machine`'s
  # properties merge, so the last `accel` is the one QEMU takes.
  defaults.virtualisation.qemu.options =
    lib.optional pkgs.stdenv.hostPlatform.isAarch64 "-cpu max,pauth=off"
    ++ lib.optional emulated "-machine accel=tcg";

  nodes = {
    a = host 4096 4;
    b = host 2048 2;

    # The cluster's relay: nixpkgs' `iroh-relay` package in a unit of the test's own, as a
    # cluster's owner writes one, here over plain HTTP. The node also leases the LAN's hosts their
    # addresses, with no router and no name server.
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
      virtualisation.restrictNetwork = true;
    };

    # The binary cache, in place of cache.nixos.org: what nixpkgs builds of a NixOS system's
    # build inputs, which a builder substitutes when it builds a host's system.
    cache = {
      services.nix-serve = {
        enable = true;
        openFirewall = true;
      };
      virtualisation = {
        additionalPaths = substitutes;
        restrictNetwork = true;
      };
    };

    # The machine `belmont` runs on, as its ordinary user `tester`, a client of the nix daemon
    # without its trust: nix with no substituter, the sources its evaluation reads, and the two
    # images `belmont build` stamps.
    deployer = {
      users.users.tester.isNormalUser = true;
      virtualisation = {
        memorySize = 4096;
        cores = 4;
        # Room for the two images `belmont build` writes in its user's home.
        diskSize = 8192;
        restrictNetwork = true;
        additionalPaths = [
          (build "a").image
          (build "base").image
        ]
        ++ map (input: input.outPath) (lib.attrValues (lib.removeAttrs inputs [ "self" ]))
        ++ [ self.outPath ];
      };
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
      declared = lib.importTOML (directory + "/infrastructure/clusters/test.toml");
      substituter = builtins.readFile (directory + "/infrastructure/modules/a/substituter.nix");
    in
    assert declared.cluster.relay == "http://${nodes.relay.networking.primaryIPAddress}:3340";
    assert lib.hasInfix "http://${nodes.cache.networking.primaryIPAddress}:5000" substituter;
    ''
      INFRASTRUCTURE = "${infrastructure}"
      COMMITTED = "${directory + "/infrastructure"}"
      SEED = "${seed}"
      QEMU_IMG = "${lib.getExe' nodes.a.virtualisation.qemu.package "qemu-img"}"
      EMULATED = ${if emulated then "True" else "False"}
    ''
    + builtins.readFile ./cluster.py;
}
