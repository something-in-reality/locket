# buildApp: an app's Rust source -> a wasm32-wasip2 component at $out/lib/<name>.wasm, plus the check
# set an app flake gates on. The plane's own rust (stable 1.96.0, toolchain.nix) with the wasip2 target
# added; hand-rolled over buildRustPackage, which targets the host and injects cargo-auditable — both
# wrong for a wasm cdylib. The outer function captures belmont's inputs; the inner is the per-app call.
{ inputs }:
{
  system,
  name,
  src,
}:
let
  pkgs = import inputs.nixpkgs {
    inherit system;
    overlays = [ inputs.rust-overlay.overlays.default ];
  };
  inherit (pkgs) lib;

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
        cp target/wasm32-wasip2/release/${name}.wasm $out/lib/${name}.wasm
        runHook postInstall
      '';
    }
  );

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
  };
}
