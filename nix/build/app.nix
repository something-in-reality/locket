# buildApp: an app's Rust source -> a wasm32-wasip2 component at $out/lib/<name>.wasm, plus the check
# set an app flake gates on. The plane's own rust (stable 1.96.0, toolchain.nix) with the wasip2 target
# added; hand-rolled over buildRustPackage, which targets the host and injects cargo-auditable — both
# wrong for a wasm cdylib. The outer function captures belmont's inputs; the inner is the per-app call.
{ inputs }:
{
  system,
  src,
}:
let
  pkgs = import inputs.nixpkgs {
    inherit system;
    overlays = [ inputs.rust-overlay.overlays.default ];
  };
  inherit (pkgs) lib;

  # Cargo.toml is the one source of the app's name; the store path and deploy identity follow it.
  name = (builtins.fromTOML (builtins.readFile (src + "/Cargo.toml"))).package.name;
  # cargo names a cdylib artifact after the crate, dashes folded to underscores; the app keeps its
  # dashed name as the store path.
  artifact = builtins.replaceStrings [ "-" ] [ "_" ] name;

  toolchain = pkgs.rust-bin.stable."1.96.0".minimal.override {
    targets = [ "wasm32-wasip2" ];
    extensions = [
      "rustfmt"
      "clippy"
    ];
  };
  rustPlatform = pkgs.makeRustPlatform {
    cargo = toolchain;
    rustc = toolchain;
  };

  # Only the files cargo and wit-bindgen read enter the build — never target/, app.toml, or schema/.
  appSrc = lib.fileset.toSource {
    root = src;
    fileset = lib.fileset.unions [
      (src + "/Cargo.toml")
      (src + "/Cargo.lock")
      (src + "/src")
      (src + "/wit")
    ];
  };
  cargoDeps = rustPlatform.importCargoLock { lockFile = src + "/Cargo.lock"; };

  # cargoSetupHook vendors the lockfile for an offline build; HOME keeps cargo's caches in the sandbox.
  common = {
    inherit cargoDeps;
    src = appSrc;
    nativeBuildInputs = [
      toolchain
      rustPlatform.cargoSetupHook
    ];
    env.HOME = "/build";
    doCheck = false;
  };

  component = pkgs.stdenv.mkDerivation (
    common
    // {
      pname = name;
      version = "0.1.0";
      buildPhase = ''
        runHook preBuild
        cargo build --release --offline --target wasm32-wasip2
        runHook postBuild
      '';
      installPhase = ''
        runHook preInstall
        mkdir -p $out/lib
        cp target/wasm32-wasip2/release/${artifact}.wasm $out/lib/${name}.wasm
        runHook postInstall
      '';
    }
  );

  # The replay harness (050 §6): a host-target binary that replays tests/fixtures through the
  # component's incoming-handler. Its own derivation, keyed on tests/replay + wit only — iterating
  # on app code rebuilds the component, never wasmtime. fmt and clippy gate here too, since appSrc
  # excludes tests/.
  harnessSrc = lib.fileset.toSource {
    root = src;
    fileset = lib.fileset.unions [
      (src + "/tests/replay")
      (src + "/wit")
    ];
  };
  harness = pkgs.stdenv.mkDerivation {
    pname = "${name}-replay-harness";
    version = "0.1.0";
    src = harnessSrc;
    sourceRoot = "source/tests/replay";
    cargoDeps = rustPlatform.importCargoLock { lockFile = src + "/tests/replay/Cargo.lock"; };
    nativeBuildInputs = [
      toolchain
      rustPlatform.cargoSetupHook
    ];
    env.HOME = "/build";
    buildPhase = ''
      runHook preBuild
      cargo fmt --all -- --check
      cargo clippy --release --offline -- --deny warnings
      cargo build --release --offline
      runHook postBuild
    '';
    installPhase = ''
      runHook preInstall
      install -Dm755 target/release/replay $out/bin/replay
      runHook postInstall
    '';
  };

  check =
    label: phase:
    pkgs.stdenv.mkDerivation (
      common
      // {
        name = "${name}-${label}";
        buildPhase = ''
          runHook preBuild
          ${phase}
          touch $out
          runHook postBuild
        '';
        dontInstall = true;
      }
    );
in
{
  inherit component;
  checks = {
    inherit component;
    fmt = check "fmt" "cargo fmt --all -- --check";
    clippy = check "clippy" "cargo clippy --release --offline --target wasm32-wasip2 --all-targets -- --deny warnings";
    validate = pkgs.runCommand "${name}-validate" { nativeBuildInputs = [ pkgs.wasm-tools ]; } ''
      wasm-tools validate ${component}/lib/${name}.wasm
      wasm-tools component wit ${component}/lib/${name}.wasm \
        | grep -q 'export wasi:messaging/incoming-handler@0.2.0-draft'
      touch $out
    '';
    # The fixture-replay test: fixture events in, the asserted transcript out (050 §6).
    replay = pkgs.runCommand "${name}-replay" { } ''
      ${harness}/bin/replay ${component}/lib/${name}.wasm ${src + "/tests/fixtures"}
      touch $out
    '';
  };
}
