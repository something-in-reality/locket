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
      { withSystem, ... }:
      let
        appModule = import ./nix/app.nix {
          inherit (inputs) rust-overlay crane treefmt-nix;
        };
      in
      {
        systems = [
          "aarch64-linux"
          "x86_64-linux"
          "aarch64-darwin"
        ];

        imports = [ appModule ];

        # The template, as every 012 application consumes it.
        flake.flakeModules.app = appModule;

        flake.nixosConfigurations =
          (import ./nix/world.nix {
            lib = inputs.nixpkgs.lib;
            nixpkgs = inputs.nixpkgs;
            disko = inputs.disko;
            root = inputs.data.outPath;
            # Host-plane binaries build on the operator's machine: native
            # for aarch64 members, cross-compiled for x86 members. The wasm
            # component is target-independent — one artifact serves every
            # host.
            palmFor =
              system:
              withSystem "aarch64-linux" (
                { config, ... }:
                let
                  native = system == "aarch64-linux";
                in
                {
                  component = "${config.packages.palm-component}/lib/palm-component.wasm";
                  hostd =
                    if native then config.packages.hostd else config.packages.hostd-x86_64;
                  iroh-relay =
                    if native then config.packages.iroh-relay else config.packages.iroh-relay-x86_64;
                }
              );
          }).nixosConfigurations;

        perSystem =
          { config, pkgs, system, ... }:
          let
            inherit (config.app012.lib) craneLib args commonArgs;

            # Cross toolchain for x86 members: rustc runs natively and emits
            # x86 code (emulated rustc segfaults under qemu). Only palm's own
            # binaries cross-build; everything else substitutes from the
            # cache.
            crossCc = pkgs.pkgsCross.gnu64.stdenv.cc;
            crossEnv = {
              CARGO_BUILD_TARGET = "x86_64-unknown-linux-gnu";
              CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER = "${crossCc}/bin/${crossCc.targetPrefix}cc";
              CC_x86_64_unknown_linux_gnu = "${crossCc}/bin/${crossCc.targetPrefix}cc";
              HOST_CC = "${pkgs.stdenv.cc}/bin/cc";
              doCheck = false;
            };
            crossInstall = bin: ''
              mkdir -p $out/bin
              cp target/x86_64-unknown-linux-gnu/release/${bin} $out/bin/
            '';
          in
          {
            app012 = {
              name = "palm-component";
              crate = "palm-core";
              keepSources = [ ".*/templates/.*" ];
              devPackages = [
                pkgs.nixos-anywhere
                pkgs.nixos-facter
              ];
              # The loopback test consumes the built component instead of
              # invoking cargo inside the sandbox.
              testEnv.PALM_COMPONENT = "${config.packages.palm-component}/lib/palm-component.wasm";
            };

            packages = {
              # Tests run once, in checks.nextest, with the component wired;
              # package builds only build.
              default = craneLib.buildPackage (
                args
                // {
                  pname = "palm";
                  cargoExtraArgs = "-p palm";
                  doCheck = false;
                }
              );

              # The host daemon: the native layer every member runs.
              hostd = craneLib.buildPackage (
                args
                // {
                  pname = "hostd";
                  cargoExtraArgs = "-p hostd";
                  doCheck = false;
                }
              );

              # The cluster relay, built from crates.io at the exact version
              # the mesh speaks — relay protocol and client must not drift.
              iroh-relay = craneLib.buildPackage {
                pname = "iroh-relay";
                version = "1.0.0-rc.1";
                src = pkgs.fetchCrate {
                  pname = "iroh-relay";
                  version = "1.0.0-rc.1";
                  hash = "sha256-FA7u8H/IJXZENJiMEUQvY2J4+gcjFlV54KSL8uMieOw=";
                };
                cargoExtraArgs = "--features server";
                doCheck = false;
                strictDeps = true;
              };

              # x86 members' binaries, cross-compiled here.
              hostd-x86_64 = craneLib.buildPackage (
                commonArgs
                // crossEnv
                // {
                  pname = "hostd";
                  cargoExtraArgs = "-p hostd";
                  installPhaseCommand = crossInstall "hostd";
                }
              );

              iroh-relay-x86_64 = craneLib.buildPackage (
                crossEnv
                // {
                  pname = "iroh-relay";
                  version = "1.0.0-rc.1";
                  src = pkgs.fetchCrate {
                    pname = "iroh-relay";
                    version = "1.0.0-rc.1";
                    hash = "sha256-FA7u8H/IJXZENJiMEUQvY2J4+gcjFlV54KSL8uMieOw=";
                  };
                  cargoExtraArgs = "--features server";
                  strictDeps = true;
                  installPhaseCommand = crossInstall "iroh-relay";
                }
              );
            };
          };
      }
    );
}
