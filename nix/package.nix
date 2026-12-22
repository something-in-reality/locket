# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names:
#
# - `default`: locket, the one package a machine installs: `bin/locket`, the command, with its
#   bash, fish and zsh completions, and `bin/locketd`, a host's kernel, each built by itself. Both
#   name the release at compile time as `LOCKET_COMPONENTS`. Its version is the workspace's.
# - `iroh-relay`: iroh's relay server, the version the workspace's `iroh` speaks.
# - `launcher`, on a Mac: the program launchd runs as the daemons `locket` and `locket-activate`.
#
# `workspace`, a module argument of each system, holds what dev.nix, the checks and an app's flake
# build with: `toolchain`; `src`, the workspace's sources, and `vendor`, the registry's crates its
# Cargo.lock names; `wasmEnv`, the C toolchain and rustc's flags of wasm32-wasip3;
# `simulationEnv`, rustc's flags of a program that contains the simulation; `component`, the one
# build of a component; `release`, each component of components/ as `<name>/`; `wit`, the WIT
# packages an app's world resolves against; `app`, an app's flake source built by it; and `deps`,
# the dependency builds of the programs and the release with what they build from, which the checks
# reuse from one commit to the next.
{ inputs, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      system,
      ...
    }:
    let
      rust =
        pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ../rust-toolchain.toml;
      toolchain = rust pkgs;
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain rust;

      inherit ((lib.importTOML ../Cargo.toml).workspace.package) version repository;

      # The components of the release, each its crate's path by its name: each crate of
      # components/, alone or in the directory of its area.
      components =
        let
          crates =
            directory:
            lib.concatLists (
              lib.mapAttrsToList (
                name: type:
                let
                  path = "${directory}/${name}";
                in
                if type != "directory" then
                  [ ]
                else if builtins.pathExists (../. + "/${path}/Cargo.toml") then
                  [ (lib.nameValuePair name path) ]
                else
                  crates path
              ) (builtins.readDir (../. + "/${directory}"))
            );
        in
        lib.listToAttrs (crates "components");

      # The workspace's Cargo sources, its WIT, each `component.toml`, and the lock files the
      # crates include; less the launcher and the fuzz targets, which are no members.
      src = lib.fileset.toSource {
        root = ../.;
        fileset =
          lib.fileset.difference
            (lib.fileset.unions [
              (craneLib.fileset.commonCargoSources ../.)
              (lib.fileset.fileFilter (
                file: file.hasExt "wit" || file.hasExt "lock" || file.name == "component.toml"
              ) ../.)
            ])
            (
              lib.fileset.unions [
                ../bin/launcher
                ../fuzz
              ]
            );
      };

      # The registry's crates as Cargo.lock names them.
      vendor = craneLib.vendorCargoDeps { inherit src; };

      llvm = pkgs.llvmPackages_23;

      # wasi-libc's headers for wasm32-wasip3, which aws-lc-rs's C compiles against: nixpkgs'
      # wasilibc source laid out by its own CMake with the unwrapped clang of rustc's LLVM. The
      # objects link against the libc.a rustc ships for the target.
      wasiSysroot = pkgs.stdenvNoCC.mkDerivation {
        pname = "wasi-sysroot-wasm32-wasip3";
        inherit (pkgs.wasilibc) version src;
        nativeBuildInputs = [
          pkgs.cmake
          pkgs.ninja
          pkgs.wasm-tools
        ];
        dontUseCmakeConfigure = true;
        buildPhase = ''
          runHook preBuild
          cmake -S . -B build -G Ninja \
            -DCMAKE_C_COMPILER=${llvm.clang-unwrapped}/bin/clang \
            -DCMAKE_AR=${llvm.llvm}/bin/llvm-ar \
            -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY \
            -DTARGET_TRIPLE=wasm32-wasip3 \
            -DUSE_WASM_COMPONENT_LD=OFF \
            -DBINDINGS_TARGET=OFF \
            -DBUILTINS_LIB=/dev/null
          ninja -C build sysroot_inc
          runHook postBuild
        '';
        installPhase = ''
          mkdir -p $out
          cp -r build/sysroot/include $out/include
        '';
      };

      # The C compiler, archiver and sysroot of the crates that compile C for wasm32-wasip3, as
      # aws-lc-rs's does, and rustc's flags for the target.
      wasmEnv = {
        CC_wasm32_wasip3 = "${llvm.clang-unwrapped}/bin/clang";
        AR_wasm32_wasip3 = "${llvm.llvm}/bin/llvm-ar";
        CFLAGS_wasm32_wasip3 = "--sysroot=${wasiSysroot}";
        CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS = "-C target-feature=+simd128";
      };

      # rustc's flags for this machine's target in a program that contains the simulation: tokio's
      # unstable interfaces, with which the runtime of a simulation draws its randomness from a seed
      # (`runtime::Builder::rng_seed`).
      simulationEnv = {
        "CARGO_TARGET_${pkgs.stdenv.hostPlatform.rust.cargoEnvVarTarget}_RUSTFLAGS" =
          "--cfg tokio_unstable";
      };

      # The components of the Cargo source `src`: each package of `crates`, a directory of `src` by
      # its package's name, built for wasm32-wasip3 in release against the registry's crates
      # `cargoVendorDir`, and laid out by nix/scripts/component.sh at the directory `into` gives of its
      # name. Each source path under the toolchain or the vendored crates is written as one outside
      # the store, so a panic's location names no store path, a component is the same bytes on
      # every platform, and the output refers to nothing that compiled it. The other arguments are
      # crane's.
      component =
        {
          src,
          crates,
          into,
          cargoVendorDir ? craneLib.vendorCargoDeps { inherit src; },
          ...
        }@args:
        let
          script = ./scripts/component.sh;
          common =
            removeAttrs args [
              "crates"
              "into"
            ]
            // {
              inherit cargoVendorDir;
              strictDeps = true;
              doCheck = false;
              env = wasmEnv // {
                CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS = lib.concatStringsSep " " [
                  wasmEnv.CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS
                  "--remap-path-prefix=${toolchain}=/rust"
                  "--remap-path-prefix=${cargoVendorDir}=/cargo"
                ];
              };
              buildPhaseCargoCommand = "cargoWithProfile build --locked --target wasm32-wasip3 $(bash ${script} packages ${
                lib.escapeShellArgs (lib.mapAttrsToList (name: crate: "${crate}#${name}") crates)
              })";
              doInstallCargoArtifacts = false;
            };
        in
        craneLib.mkCargoDerivation (
          common
          // {
            cargoArtifacts = craneLib.buildDepsOnly common;
            disallowedReferences = [
              toolchain
              cargoVendorDir
            ];
            installPhaseCommand = lib.concatStrings (
              lib.mapAttrsToList (name: crate: ''
                bash ${script} layout target/wasm32-wasip3/release ${name} ${crate} ${into name}
              '') crates
            );
          }
        );

      # The WIT packages of locket and of WASI, which an app's world resolves against as `deps/`.
      wit = pkgs.runCommand "locket-wit" { } ''
        mkdir $out
        cp -r ${../crates/locket/wit}/*.wit ${../crates/locket/wit/deps}/* $out/
      '';

      # The app of the flake source `source`: its one package, a component laid out as the output
      # itself, from its Cargo sources and its WIT, with `wit` as the `deps/` it does not have. Its
      # dependency `locket` is the crate of the workspace's sources `src`, linked at `locket/`, in
      # place of the revision of locket's repository its Cargo.lock names, so the crate and `wit`
      # are of one revision. The lock is resolved again among the registry's crates that it and the
      # workspace's Cargo.lock name.
      app =
        source:
        let
          appSrc = lib.cleanSourceWith {
            src = source;
            filter = path: type: lib.hasSuffix ".wit" path || craneLib.filterCargoSources path type;
            name = "source";
          };
          inherit (craneLib.crateNameFromCargoToml { src = appSrc; }) pname;
          lock = "${appSrc}/Cargo.lock";
        in
        component {
          src = appSrc;
          crates.${pname} = ".";
          into = _: "$out";
          cargoVendorDir = craneLib.vendorMultipleCargoDeps {
            cargoLockParsedList = [
              (lib.importTOML ../Cargo.lock)
            ]
            ++ lib.optional (builtins.pathExists lock) {
              package = lib.filter (
                crate: !lib.hasPrefix "git+${repository}" (crate.source or "")
              ) (lib.importTOML lock).package;
            };
          };
          postUnpack = ''
            mkdir -p "$sourceRoot/deps"
            cp -rn --no-preserve=mode ${wit}/. "$sourceRoot/deps/"
            ln -s ${src} "$sourceRoot/locket"
          '';
          preBuild = ''
            cargo add --offline --path locket/crates/locket
          '';
        };

      # The release: each component as `<name>/` of it.
      release = component {
        pname = "locket-release";
        inherit src version;
        cargoVendorDir = vendor;
        crates = components;
        into = name: "$out/${name}";
      };

      # The program of the workspace's package `crate`, built by itself with the environment `env`: cargo
      # gives the packages it builds together each other's features, and a host's kernel has none that
      # only the command's simulation needs. It names the release at compile time.
      program =
        crate: env:
        let
          common = {
            pname = crate;
            inherit src version env;
            strictDeps = true;
            cargoVendorDir = vendor;
            doCheck = false;
            cargoExtraArgs = "--locked -p ${crate}";
          };
        in
        craneLib.buildPackage (
          common
          // {
            cargoArtifacts = craneLib.buildDepsOnly common;
            env = env // {
              LOCKET_COMPONENTS = release;
            };
          }
        );
      cli = program "cli" simulationEnv;
      locketd = program "locketd" { };

      locket = pkgs.symlinkJoin {
        pname = "locket";
        inherit version;
        paths = [
          cli
          locketd
        ];
        nativeBuildInputs = [ pkgs.installShellFiles ];
        postBuild = lib.optionalString (pkgs.stdenv.buildPlatform.canExecute pkgs.stdenv.hostPlatform) ''
          installShellCompletion --cmd locket \
            --bash <(COMPLETE=bash $out/bin/locket) \
            --fish <(COMPLETE=fish $out/bin/locket) \
            --zsh <(COMPLETE=zsh $out/bin/locket)
        '';
        meta = {
          mainProgram = "locket";
          description = "Run your machines and accounts";
          homepage = "https://github.com/something-in-reality/locket";
          license = lib.licenses.mit;
          platforms = lib.platforms.linux ++ lib.platforms.darwin;
        };
      };
    in
    {
      _module.args.workspace = {
        inherit
          toolchain
          src
          vendor
          wasmEnv
          simulationEnv
          component
          release
          wit
          app
          ;
        deps = {
          cli = cli.cargoArtifacts;
          locketd = locketd.cargoArtifacts;
          release = release.cargoArtifacts;
          sysroot = wasiSysroot;
          inherit vendor toolchain;
        };
      };

      packages = {
        default = locket;
        # iroh's relay server, from its crate and the lock file it publishes, at the version
        # Cargo.lock holds.
        iroh-relay = pkgs.rustPlatform.buildRustPackage rec {
          pname = "iroh-relay";
          inherit (lib.findFirst (crate: crate.name == pname) null (lib.importTOML ../Cargo.lock).package)
            version
            ;
          src = pkgs.fetchCrate {
            inherit pname version;
            hash = "sha256-mqXLSG0EzJpHkMqY4dF78VUIkV+gF53z518+tbGGOxs=";
          };
          cargoHash = "sha256-sZLtJ1cbURtgtsLKZQnUX6HibevRj+05ttFJpTMVuAo=";
          buildFeatures = [ "server" ];
          cargoBuildFlags = [
            "--bin"
            "iroh-relay"
          ];
          doCheck = false;
          meta.mainProgram = "iroh-relay";
        };
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
        # `bin/Locket`, its one file built by `launcher-nixpkgs`'s rustc alone, so neither its
        # store path nor its bytes change with the locket's nixpkgs or with locket. Its store path
        # is made of the file's bytes, comments included: any edit of the file is a new program to
        # macOS, which each Mac's owner grants Full Disk Access again.
        launcher =
          let
            launcherPkgs = inputs.launcher-nixpkgs.legacyPackages.${system};
          in
          launcherPkgs.runCommandCC "locket-launcher"
            {
              nativeBuildInputs = [ launcherPkgs.rustc ];
              meta.mainProgram = "Locket";
            }
            ''
              mkdir -p $out/bin
              rustc --edition 2024 -C opt-level=2 -C strip=symbols -o $out/bin/Locket \
                ${../bin/launcher/main.rs}
            '';
      };
    };
}
