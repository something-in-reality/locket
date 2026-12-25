# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names:
#
# - `default`: locket, the one package a machine installs: `bin/locket`, the command, with its
#   bash, fish and zsh completions; `bin/locketd`, a host's kernel; and `bin/locket-trial`, which
#   switches a host to another system. Each is built by itself. The command names the release at
#   compile time as `LOCKET_COMPONENTS`. Its version is the file `version`.
# - `iroh-relay`: iroh's relay server, the version the workspace's `iroh` speaks.
# - `launcher`, on a Mac: the program launchd runs as the daemons `locket` and `locket-activate`.
#
# `workspace`, a module argument of each system, holds what dev.nix, the checks and an app's flake build with:
# `toolchain`; `src`, the workspace's sources, and `vendor`, the registry's crates its Cargo.lock names;
# `wasmEnv`, the C toolchain and rustc's flags of wasm32-wasip3; `component`, the one build of a component;
# `release`, each component of locket's as `<name>/`; `wit`, the WIT packages an app's world resolves against;
# `app`, an app's flake source built by it; `patch`, cargo's configuration that has such a source use the
# crates of these sources; and `deps`, the dependency builds of the programs and the release with what they
# build from, which the checks reuse from one commit to the next.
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

      inherit ((lib.importTOML ../Cargo.toml).workspace.package) repository;
      version = lib.fileContents ../version;

      components = import ./components.nix lib;

      # The workspace's Cargo sources, its WIT, its version, and the lock files the crates include; less the launcher,
      # which is no member.
      src = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.difference (lib.fileset.unions [
          (craneLib.fileset.commonCargoSources ../.)
          ../version
          (lib.fileset.fileFilter (file: file.hasExt "wit" || file.hasExt "lock") ../.)
        ]) ../bin/launcher;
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

      # The dependencies of what crane builds with `args`, which are the same for each release that
      # names the same crates.
      dependencies = args: craneLib.buildDepsOnly (args // { version = "0.0.0"; });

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
            cargoArtifacts = dependencies common;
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
        cp -r ${../core/locket/wit}/*.wit ${../core/locket/wit/deps}/* $out/
      '';

      # The crates that an app or a provider is written against, each a folder of `core/`.
      crates = [
        "locket"
        "controller"
        "provider"
      ];

      # Those of `crates` that the Cargo manifest `manifest` depends on.
      used =
        manifest:
        lib.filter (
          crate: manifest.dependencies or { } ? ${crate} || manifest.dev-dependencies or { } ? ${crate}
        ) crates;

      patch =
        source:
        let
          patched = lib.genAttrs (used (lib.importTOML "${source}/Cargo.toml")) (crate: {
            path = "${src}/core/${crate}";
          });
        in
        (pkgs.formats.toml { }).generate "config.toml" (
          lib.optionalAttrs (patched != { }) { patch.${repository} = patched; }
        );

      # The app of the flake source `source`: `component`, its one package, laid out as the output itself,
      # from its Cargo sources and its WIT, with `wit` in its `deps/`. Each of its dependencies that is of
      # `crates` is that crate of the workspace's sources `src`, linked at `locket/`, in place of the revision
      # of locket's repository its Cargo.lock names, so the crates and `wit` are of one revision. `prepare` is
      # a script that runs in the sources before the build. The lock is resolved again among the registry's
      # crates that it and the workspace's Cargo.lock name. And `tests`, its tests, run where they are built.
      app = building { inherit src wit; };
      building =
        {
          src,
          wit,
          prepare ? "",
        }:
        source:
        let
          appSrc = lib.cleanSourceWith {
            src = source;
            filter = path: type: lib.hasSuffix ".wit" path || craneLib.filterCargoSources path type;
            name = "source";
          };
          manifest = lib.importTOML "${appSrc}/Cargo.toml";
          pname = manifest.package.name;
          linked = lib.mapAttrs (
            _:
            lib.mapAttrs (
              crate: dependency:
              if lib.elem crate crates then
                removeAttrs dependency [
                  "branch"
                  "git"
                  "rev"
                  "tag"
                ]
                // {
                  path = "locket/core/${crate}";
                }
              else
                dependency
            )
          );
          written = (pkgs.formats.toml { }).generate "Cargo.toml" (
            manifest
            // linked (
              lib.getAttrs (lib.intersectLists [ "dependencies" "dev-dependencies" ] (
                lib.attrNames manifest
              )) manifest
            )
          );
          lock = "${appSrc}/Cargo.lock";
          sources = {
            src = appSrc;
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
              cp -r --no-preserve=mode ${wit}/. "$sourceRoot/deps/"
            ''
            + lib.optionalString (used manifest != [ ]) ''
              ln -s ${src} "$sourceRoot/locket"
              cp --no-preserve=mode ${written} "$sourceRoot/Cargo.toml"
            ''
            + lib.optionalString (prepare != "") ''
              (cd "$sourceRoot" && ${prepare})
            '';
            # The artifacts have a stand-in for the app's own crate. Its sources have to be newer than those for
            # cargo to compile them, and in the store every file is of one age.
            preBuild = ''
              find . -path ./target -prune -o -name '*.rs' -exec touch {} +
              cargo update --offline --workspace
            '';
          };
          tested = sources // {
            pname = "${pname}-tests";
            strictDeps = true;
          };
        in
        {
          component = component (
            sources
            // {
              crates.${pname} = ".";
              into = _: "$out";
            }
          );
          tests = craneLib.cargoTest (tested // { cargoArtifacts = dependencies tested; });
        };

      # `app` as an earlier locket builds it, whose `locket:controller` has the version `4.0.0-before`, which
      # every later one of the same major version serves.
      before =
        let
          of =
            name: files:
            pkgs.runCommand "${name}-before" { } ''
              cp -r --no-preserve=mode ${files} $out
              cd $out && ${older}
            '';
          older = "find . -type f '(' -name '*.rs' -o -name '*.wit' ')' -exec sed -Ei 's#(locket:controller[a-z/-]*@[0-9.]+)([^0-9.-]|$)#\\1-before\\2#g' {} +";
        in
        building {
          src = of "source" src;
          wit = of "wit" wit;
          prepare = older;
        };

      # The format of the release's declarations: a number of its sources, which are the same on every
      # platform.
      format = lib.fromHexString (lib.substring 0 8 (builtins.hashString "sha256" (baseNameOf "${src}")));

      # The release: each component as `<name>/` of it, and its `format`.
      release =
        (component {
          pname = "locket-release";
          inherit src version;
          cargoVendorDir = vendor;
          crates = components;
          into = name: "$out/${name}";
        }).overrideAttrs
          { postInstall = "echo ${toString format} > $out/format"; };

      # The program of the workspace's package `crate`, built by itself, as cargo gives the packages it
      # builds together each other's features. The command names the release at compile time.
      program =
        crate:
        let
          common = {
            pname = crate;
            inherit src version;
            strictDeps = true;
            cargoVendorDir = vendor;
            doCheck = false;
            cargoExtraArgs = "--locked -p ${crate}";
          };
        in
        craneLib.buildPackage (
          common
          // {
            cargoArtifacts = dependencies (
              common // { buildPhaseCargoCommand = "cargoWithProfile build ${common.cargoExtraArgs}"; }
            );
            env.LOCKET_COMPONENTS = release;
          }
        );
      cli = program "cli";
      locketd = program "locketd";
      trial = program "trial";

      locket = pkgs.symlinkJoin {
        pname = "locket";
        inherit version;
        passthru = {
          inherit format;
          components = release;
        };
        paths = [
          cli
          locketd
          trial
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
          component
          release
          wit
          app
          before
          patch
          ;
        deps = {
          cli = cli.cargoArtifacts;
          locketd = locketd.cargoArtifacts;
          trial = trial.cargoArtifacts;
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
