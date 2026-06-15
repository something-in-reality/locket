# palm — the tool. Reads a cluster-data repo (the `data` input; the CLI
# wires it on every invocation) and produces machines from it.
#
# The 012 application shape lives in nix/app.nix, exported as
# `flakeModules.app`; palm is the first app of its own template, so this
# flake imports the same module every scaffolded app does and adds only
# what makes palm palm: the CLI, hostd, and nixosConfigurations.
{
  description = "palm — reads cluster data, produces machines (012 host plane)";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";

    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    crane.url = "github:ipetkov/crane";

    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    disko = {
      url = "github:nix-community/disko";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # The cluster-data repo this palm builds from; the CLI wires the real
    # location on every invocation.
    data = {
      url = "git+file:///home/dyl/infra";
      flake = false;
    };
  };

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } (
      { withSystem, lib, ... }:
      let
        systems = [
          "aarch64-linux"
          "x86_64-linux"
          "aarch64-darwin"
        ];

        # The system palm's host-plane binaries build from — the operator's
        # machine. One declared fact, not a mechanism; it dissolves when the
        # fleet gains a builder per member architecture.
        buildSystem = "aarch64-linux";

        appModule = import ./nix/app.nix {
          inherit (inputs) rust-overlay crane treefmt-nix;
        };

        # The scaffold template, defined once and aliased to `default` so
        # `nix flake init -t <palm>` and `<palm>#app` never drift apart.
        appTemplate = {
          path = ./templates/app;
          description = "A 012 application — a wasm component on the palm template";
        };
      in
      {
        inherit systems;

        imports = [ appModule ];

        # The template, as every 012 application consumes it.
        flake.flakeModules.app = appModule;

        # The scaffold is a flake template now — no binary. `nix flake init
        # -t <palm>#app` copies a minimal app whose name lives in one place
        # (app012.name); the crate and WIT package stay generic.
        flake.templates.app = appTemplate;
        flake.templates.default = appTemplate;

        flake.nixosConfigurations =
          (import ./nix/world.nix {
            lib = inputs.nixpkgs.lib;
            nixpkgs = inputs.nixpkgs;
            disko = inputs.disko;
            root = inputs.data.outPath;
            # Host-plane binaries build on the operator's machine — native
            # for its own architecture, cross-compiled for the rest. The
            # wasm component is target-independent: one artifact serves
            # every host.
            palmFor =
              system:
              withSystem buildSystem (
                { config, ... }:
                let
                  suffix = if system == buildSystem then "" else "-${system}";
                in
                {
                  component = "${config.packages.palm-component}/lib/palm-component.wasm";
                  hostd = config.packages."hostd${suffix}";
                  iroh-relay = config.packages."iroh-relay${suffix}";
                }
              );
          }).nixosConfigurations;

        perSystem =
          {
            config,
            pkgs,
            system,
            ...
          }:
          let
            inherit (config.app012.lib) craneLib args commonArgs;

            # The relay is the iroh-relay binary with its `server` feature —
            # a build cargo cannot request from the workspace (features can't
            # be set on a transitive dep), so it is fetched and built as its
            # own crate. The version comes from the lock that already pins
            # iroh-relay (a dep of the iroh client), so relay and client
            # cannot drift. The hash is the one irreducible literal:
            # fetchCrate hashes the unpacked source, distinct from the lock's
            # .crate-tarball checksum, so it cannot be derived from the lock.
            irohRelayVersion =
              let
                lock = builtins.fromTOML (builtins.readFile ./Cargo.lock);
              in
              (builtins.head (builtins.filter (p: p.name == "iroh-relay") lock.package)).version;
            irohRelaySrc = pkgs.fetchCrate {
              pname = "iroh-relay";
              version = irohRelayVersion;
              hash = "sha256-FA7u8H/IJXZENJiMEUQvY2J4+gcjFlV54KSL8uMieOw=";
            };

            # Host-plane binaries for every other Linux member architecture,
            # cross-compiled from this one: rustc runs natively and emits
            # foreign code (emulated rustc segfaults under qemu). The
            # mechanism names no architecture; rust-toolchain.toml must
            # carry std for each target. Everything else substitutes from
            # the cache.
            crossSystems = builtins.filter (s: s != system && lib.hasSuffix "-linux" s) systems;
            crossFor =
              s:
              let
                cc =
                  (import inputs.nixpkgs {
                    localSystem = system;
                    crossSystem = s;
                  }).stdenv.cc;
                target = builtins.replaceStrings [ "-linux" ] [ "-unknown-linux-gnu" ] s;
                caps = lib.toUpper (builtins.replaceStrings [ "-" ] [ "_" ] target);
              in
              {
                inherit target;
                env = {
                  CARGO_BUILD_TARGET = target;
                  "CARGO_TARGET_${caps}_LINKER" = "${cc}/bin/${cc.targetPrefix}cc";
                  "CC_${builtins.replaceStrings [ "-" ] [ "_" ] target}" = "${cc}/bin/${cc.targetPrefix}cc";
                  HOST_CC = "${pkgs.stdenv.cc}/bin/cc";
                  doCheck = false;
                };
              };
            crossPackages = lib.listToAttrs (
              lib.concatMap (
                s:
                let
                  cross = crossFor s;
                  install = bin: ''
                    mkdir -p $out/bin
                    cp target/${cross.target}/release/${bin} $out/bin/
                  '';
                in
                [
                  {
                    name = "hostd-${s}";
                    value = craneLib.buildPackage (
                      commonArgs
                      // cross.env
                      // {
                        pname = "hostd";
                        cargoExtraArgs = "-p hostd";
                        installPhaseCommand = install "hostd";
                      }
                    );
                  }
                  {
                    name = "iroh-relay-${s}";
                    value = craneLib.buildPackage (
                      cross.env
                      // {
                        pname = "iroh-relay";
                        version = irohRelayVersion;
                        src = irohRelaySrc;
                        cargoExtraArgs = "--features server";
                        strictDeps = true;
                        installPhaseCommand = install "iroh-relay";
                      }
                    );
                  }
                ]
              ) crossSystems
            );
          in
          {
            app012 = {
              name = "palm-component";
              crate = "control";
              devPackages = [
                pkgs.nixos-anywhere
                pkgs.nixos-facter
                pkgs.sshpass
                # Deploy drives tofu with nix-pinned providers — init never
                # downloads; tokens come from the environment.
                (pkgs.opentofu.withPlugins (p: [
                  p.digitalocean_digitalocean
                  p.cloudflare_cloudflare
                ]))
              ];
              # The loopback test consumes the built component instead of
              # invoking cargo inside the sandbox.
              testEnv.PALM_COMPONENT = "${config.packages.palm-component}/lib/palm-component.wasm";
            };

            packages = {
              # Package builds only build; tests run once in checks.nextest
              # with the component wired. The default package is the control
              # component (from app.nix), like any app on the template.

              # The host daemon: the native layer every member runs.
              hostd = craneLib.buildPackage (
                args
                // {
                  pname = "hostd";
                  cargoExtraArgs = "-p hostd";
                  doCheck = false;
                }
              );

              # The reconciler: the daemon that owns deploy, and the
              # break-glass tool that runs one pass by hand.
              reconciler = craneLib.buildPackage (
                args
                // {
                  pname = "reconciler";
                  cargoExtraArgs = "-p reconciler";
                  doCheck = false;
                }
              );

              # The cluster relay: the iroh-relay binary at the version the
              # lock pins for the iroh client (see irohRelaySrc), built with
              # its server feature.
              iroh-relay = craneLib.buildPackage {
                pname = "iroh-relay";
                version = irohRelayVersion;
                src = irohRelaySrc;
                cargoExtraArgs = "--features server";
                doCheck = false;
                strictDeps = true;
              };

              # The generic DigitalOcean seed image: droplets are born NixOS
              # with the platform's own networking integration (kexec'd
              # guests fall off DO's fabric — the day that proved it is in
              # the ledger). Uploaded once; machines from it converge as
              # members. Keys come from the data repo's identity-ssh.
              digitalocean-image =
                (inputs.nixpkgs.lib.nixosSystem {
                  system = "x86_64-linux";
                  modules = [
                    "${inputs.nixpkgs}/nixos/modules/virtualisation/digital-ocean-image.nix"
                    (import (inputs.data + "/features/identity-ssh/default.nix")).nixos
                    (
                      { pkgs, ... }:
                      {
                        # deploy observes a newborn's hardware before its
                        # first converge.
                        environment.systemPackages = [ pkgs.nixos-facter ];
                        system.stateVersion = "25.11";
                      }
                    )
                  ];
                }).config.system.build.digitalOceanImage;
            }
            // crossPackages;
          };
      }
    );
}
