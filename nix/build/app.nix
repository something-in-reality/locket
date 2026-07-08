# buildApp: an app's Rust source -> a wasm32-wasip2 component at $out/lib/<name>.wasm, plus the
# check set an app flake gates on. The plane's own rust (stable 1.96.0, toolchain.nix) with the
# wasip2 target added; hand-rolled over buildRustPackage, which targets the host and injects
# cargo-auditable — both wrong for a wasm cdylib. The replay check runs belmont's 012-replay (the
# production host in its harness seat) against the app's fixtures, with an ephemeral postgres in
# the sandbox. The outer function captures belmont's inputs; the inner is the per-app call.
{ inputs, withSystem }:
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

  replay = withSystem system ({ config, ... }: config.packages.replay);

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

  # What 012-replay reads beside the component: the manifest, the annexes, both tapes.
  contract = lib.fileset.toSource {
    root = src;
    fileset = lib.fileset.unions [
      (src + "/app.toml")
      (src + "/interface")
      (src + "/tests/fixtures")
    ];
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
    # Fixture-replay: both tapes, the real host, an ephemeral postgres in the sandbox.
    replay =
      pkgs.runCommand "${name}-replay"
        {
          nativeBuildInputs = [
            replay
            pkgs.postgresql
          ];
        }
        ''
          012-replay ${contract} ${component}/lib/${name}.wasm
          touch $out
        '';
  };
}
