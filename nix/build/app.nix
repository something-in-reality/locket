# buildApp: an app's Rust source -> a wasm32-wasip2 component at $out/lib/<name>.wasm, plus the
# check set an app flake gates on. Built through the plane's crane toolchain (toolchain.nix) with
# the wasip2 target, one deps-only artifact set feeding the build and the clippy check. The
# replay check runs belmont's belmont-replay (the production host in its harness seat) against the
# app's fixtures, with an ephemeral postgres in the sandbox. The outer function captures
# belmont's flake context; the inner is the per-app call.
{ withSystem }:
{
  system,
  src,
}:
withSystem system (
  { config, pkgs, ... }:
  let
    inherit (pkgs) lib;
    inherit (config.palmBuild) craneLib;

    # Cargo.toml is the one source of the app's name; the store path and deploy identity follow it.
    package = (builtins.fromTOML (builtins.readFile (src + "/Cargo.toml"))).package;
    name = package.name;
    # cargo names a cdylib artifact after the crate, dashes folded to underscores; the app keeps its
    # dashed name as the store path.
    artifact = builtins.replaceStrings [ "-" ] [ "_" ] name;

    # Only the files cargo reads enter the build: build.rs derives from app.toml and
    # interface/{wit,messages} — never target/ or tests/.
    appSrc = lib.fileset.toSource {
      root = src;
      fileset = lib.fileset.unions [
        (src + "/Cargo.toml")
        (src + "/Cargo.lock")
        (src + "/build.rs")
        (src + "/app.toml")
        (src + "/src")
        (src + "/interface")
      ];
    };

    common = {
      pname = name;
      inherit (package) version;
      src = appSrc;
      strictDeps = true;
      CARGO_BUILD_TARGET = "wasm32-wasip2";
      doCheck = false;
    };
    cargoArtifacts = craneLib.buildDepsOnly common;

    component = craneLib.buildPackage (
      common
      // {
        inherit cargoArtifacts;
        installPhaseCommand = ''
          mkdir -p $out/lib
          cp target/wasm32-wasip2/release/${artifact}.wasm $out/lib/${name}.wasm
        '';
      }
    );

    # What a host reads beside the component: the manifest, the annexes, both tapes. belmont-replay
    # takes it as its first argument; runtime's loop proof reads the same directory, so neither
    # depends on an unfiltered checkout being there.
    contract = lib.fileset.toSource {
      root = src;
      fileset = lib.fileset.unions [
        (src + "/app.toml")
        (src + "/interface")
        (src + "/tests/fixtures")
      ];
    };
  in
  {
    inherit component contract;
    checks = {
      inherit component;
      fmt = craneLib.cargoFmt common;
      clippy = craneLib.cargoClippy (
        common
        // {
          inherit cargoArtifacts;
          cargoClippyExtraArgs = "--all-targets -- --deny warnings";
        }
      );
      validate = pkgs.runCommand "${name}-validate" { nativeBuildInputs = [ pkgs.wasm-tools ]; } ''
        wasm-tools validate ${component}/lib/${name}.wasm
        wasm-tools component wit ${component}/lib/${name}.wasm \
          | grep -q 'export wasi:messaging/incoming-handler@0.2.0-draft'
        touch $out
      '';
      # Fixture-replay: both tapes, the real host, an ephemeral postgres in the sandbox.
      replay =
        pkgs.runCommand "${name}-replay"
          {
            nativeBuildInputs = [
              config.packages.replay
              pkgs.postgresql
            ];
          }
          ''
            belmont-replay ${contract} ${component}/lib/${name}.wasm
            touch $out
          '';
    };
  }
)
