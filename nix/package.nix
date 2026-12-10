# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names, with one
# dependency-only build per target:
#
# - `components`: the release, every crate under components/ built for wasm32-wasip3 in release,
#   as `<name>/component.wasm` beside `<name>/world.wit`, `<name>/deps/` and
#   `<name>/component.toml`.
# - `examples`: the example components under examples/, which the tests load; none is of the
#   release.
# - `locket`: the `locket` command, which reads that directory from `LOCKET_COMPONENTS` and the
#   published base images from `LOCKET_IMAGES`, both named at build time.
# - `kernel`: `locket-kernel`, the program a host runs, with the release and no image, so a host's
#   store holds the components of its release from the start and its closure no image.
# - `launcher`, on a Mac: the program launchd runs as the daemons `locket` and `locket-activate`.
# - `iroh-relay`: iroh's relay server, which an edge runs where the locket states a relay.
#
# `workspace`, a module argument of each system, holds what checks.nix and dev.nix build with.
{
  inputs,
  lib,
  ...
}:
let
  cargo = (lib.importTOML ../Cargo.toml).workspace;

  # The workspace's members by path, each `<dir>/*` as the directories under `<dir>`.
  members = lib.concatMap (
    member:
    let
      dir = lib.removeSuffix "/*" member;
    in
    if dir == member then
      [ member ]
    else
      map (name: "${dir}/${name}") (
        lib.attrNames (lib.filterAttrs (_: type: type == "directory") (builtins.readDir (../. + "/${dir}")))
      )
  ) cargo.members;

  # The names of the members under `dir`, each its directory's and its package's.
  under = dir: map (lib.removePrefix "${dir}/") (lib.filter (lib.hasPrefix "${dir}/") members);
  componentNames = under "components";
  # The examples that are components, each with its `world.wit`; the others are libraries.
  exampleNames = lib.filter (name: builtins.pathExists (../examples + "/${name}/world.wit")) (
    under "examples"
  );
in
{
  perSystem =
    {
      lib,
      pkgs,
      system,
      ...
    }:
    let
      toolchain =
        pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ../rust-toolchain.toml;
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;

      inherit (cargo.package) version;

      # The workspace's Cargo sources, its WIT with each link of a package's `deps/`, each
      # `component.toml`, nextest's configuration, the compile-fail tests' expected messages, and
      # the fixtures: the crate `tests` and each member's `tests/`; less the
      # proofs and the launcher, which are not members.
      src = lib.fileset.toSource {
        root = ../.;
        fileset =
          lib.fileset.difference
            (lib.fileset.unions (
              [
                (craneLib.fileset.commonCargoSources ../.)
                (lib.fileset.fileFilter (
                  file:
                  file.hasExt "wit"
                  || file.hasExt "stderr"
                  || file.hasExt "lock"
                  || file.name == "component.toml"
                  || file.type == "symlink"
                ) ../.)
                ../.config
                ../tests
              ]
              ++ map (member: lib.fileset.maybeMissing (../. + "/${member}/tests")) members
            ))
            (
              lib.fileset.unions [
                (lib.fileset.maybeMissing ../proofs)
                ../bin/launcher
              ]
            );
      };

      # The registry's crates as Cargo.lock names them, which every WebAssembly build compiles.
      vendor = craneLib.vendorCargoDeps { inherit src; };

      # ring's C compiled for wasm32-wasip3 by the unwrapped clang of rustc's LLVM, whose objects
      # link with WASI 0.3's cooperative threading, and archived by its llvm-ar; 128-bit SIMD,
      # which wasmtime compiles to the host's vector instructions; and each source path under the
      # toolchain or the vendored crates written as one outside the store, so a panic's location
      # names no store path and a component is the same bytes on every platform.
      wasmEnv =
        let
          llvm = pkgs.llvmPackages_23;
        in
        {
          CC_wasm32_wasip3 = "${llvm.clang-unwrapped}/bin/clang";
          AR_wasm32_wasip3 = "${llvm.llvm}/bin/llvm-ar";
          CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS = lib.concatStringsSep " " [
            "-C target-feature=+simd128"
            "--remap-path-prefix=${toolchain pkgs}=/rust"
            "--remap-path-prefix=${vendor}=/cargo"
          ];
        };

      # The file the release build writes for the package `name`.
      built = name: "target/wasm32-wasip3/release/${lib.replaceStrings [ "-" ] [ "_" ] name}.wasm";

      # The dummy source of a dependency-only build: crane's, with a test target for the crate
      # `tests`, whose only targets are the files of its `tests/`, which crane's leaves out; and
      # the shim `wasi`, a dependency that patches the registry's, as its source states it.
      dummy = {
        extraDummyScript = ''
          mkdir -p $out/tests/tests
          echo 'fn main() {}' > $out/tests/tests/dummy.rs
          cp -f ${src}/shim/wasi/src/lib.rs $out/shim/wasi/src/lib.rs
        '';
      };

      # The release build of the WebAssembly packages `names`, each version-qualified, as `log`
      # alone is also a crate of the registry.
      wasm = pname: names: {
        inherit src version pname;
        strictDeps = true;
        cargoVendorDir = vendor;
        env = wasmEnv;
        buildPhaseCargoCommand = "cargoWithProfile build --locked --target wasm32-wasip3 ${
          lib.concatMapStringsSep " " (name: "-p ${name}@${version}") names
        }";
        doCheck = false;
        doInstallCargoArtifacts = false;
      };

      # The dependencies of the components and the examples, as their release build compiles them.
      wasmDeps = craneLib.buildDepsOnly (wasm "locket-wasm" (componentNames ++ exampleNames) // dummy);

      # The release: each component as `<name>/component.wasm` beside its `world.wit`, `deps/` and
      # `component.toml`.
      components = craneLib.mkCargoDerivation (
        wasm "locket-components" componentNames
        // {
          cargoArtifacts = wasmDeps;
          # A host's system holds the release, and nothing that compiled it.
          disallowedReferences = [
            (toolchain pkgs)
            vendor
          ];
          installPhaseCommand = ''
            mkdir -p $out
            ${lib.concatMapStrings (name: ''
              install -D -m 0444 ${built name} $out/${name}/component.wasm
              install -m 0444 components/${name}/world.wit $out/${name}/world.wit
              install -m 0444 components/${name}/component.toml $out/${name}/component.toml
              if [ -d components/${name}/deps ]; then
                cp -rL components/${name}/deps $out/${name}/deps
                chmod -R a-w $out/${name}/deps
              fi
            '') componentNames}
          '';
        }
      );

      # Each example component as its release build names it, which the tests load.
      examples = craneLib.mkCargoDerivation (
        wasm "locket-examples" exampleNames
        // {
          cargoArtifacts = wasmDeps;
          installPhaseCommand = ''
            mkdir -p $out
            ${lib.concatMapStrings (name: ''
              install -m 0444 ${built name} $out/
            '') exampleNames}
          '';
        }
      );

      # The published base image of each Linux platform, `<system>.raw.zst`, from the flake's input
      # `image-<system>`. Each is a file of the directory itself, which a grant of the directory
      # reaches.
      images = pkgs.runCommand "locket-images" { } ''
        mkdir -p $out
        ${lib.concatStrings (
          lib.mapAttrsToList (name: input: ''
            install -m 0444 ${input.outPath} $out/${lib.removePrefix "image-" name}.raw.zst
          '') (lib.filterAttrs (name: _: lib.hasPrefix "image-" name) inputs)
        )}
      '';

      native = {
        inherit src version;
        pname = "locket";
        strictDeps = true;
      };

      # What the native crates name at compile time: the OpenSSH `ssh` runs, one that reads nothing
      # under /etc/ssh.
      nativeEnv = {
        LOCKET_OPENSSH = "${pkgs.opensshPackages.openssh}";
      };

      # The native dependencies as the binary's release build, clippy and the tests compile them.
      nativeDeps = craneLib.buildDepsOnly (
        native
        // dummy
        // {
          buildPhaseCargoCommand = ''
            cargo build --locked --release -p locket-cli -p kernel
            cargo check --locked --workspace --all-targets
            cargo test --locked --workspace --no-run
          '';
          doCheck = false;
        }
      );

      # The binary `program` of the package `package`, reading the directories `env` names.
      binary =
        {
          pname,
          package,
          program,
          description,
        }:
        env:
        craneLib.buildPackage (
          native
          // {
            inherit pname;
            cargoArtifacts = nativeDeps;
            cargoExtraArgs = "--locked -p ${package} --bin ${program}";
            env =
              nativeEnv
              // lib.mapAttrs (_: toString) env
              // {
                LOCKET_VERSION = version;
              };
            doCheck = false;
            meta = {
              mainProgram = program;
              inherit description;
              homepage = "https://github.com/something-in-reality/locket";
              license = lib.licenses.mit;
              platforms = lib.platforms.linux ++ lib.platforms.darwin;
            };
          }
        );
    in
    {
      _module.args.workspace = {
        inherit
          craneLib
          native
          nativeEnv
          nativeDeps
          components
          examples
          componentNames
          built
          wasmEnv
          ;
        toolchain = toolchain pkgs;
      };

      packages = rec {
        inherit components;
        locket =
          binary
            {
              pname = "locket";
              package = "locket-cli";
              program = "locket";
              description = "Run your machines and accounts";
            }
            {
              LOCKET_COMPONENTS = components;
              LOCKET_IMAGES = images;
            };
        kernel =
          binary
            {
              pname = "locket-kernel";
              package = "kernel";
              program = "locket-kernel";
              description = "A host's kernel";
            }
            {
              LOCKET_COMPONENTS = components;
            };
        # iroh's relay server, the `iroh-relay` of the version the workspace's `iroh` speaks, from
        # its crate and the lock file it publishes.
        iroh-relay = craneLib.buildPackage rec {
          pname = "iroh-relay";
          version = "1.6.0";
          src = pkgs.fetchCrate {
            inherit pname version;
            hash = "sha256-F7RMXJTjBQJBQeKpeFeREMrLqcyn9J22I9z5HxNWrQE=";
          };
          cargoExtraArgs = "--locked --features server --bin iroh-relay";
          doCheck = false;
          meta.mainProgram = "iroh-relay";
        };
        default = locket;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
        # `bin/Locket`, its one file built by `launcher-nixpkgs`'s rustc alone, so neither its
        # store path nor its bytes change with the locket's nixpkgs or with locket.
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
