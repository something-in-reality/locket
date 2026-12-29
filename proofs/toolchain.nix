# Charon, Aeneas and Lean, as their projects release them, and the part of Mathlib that Aeneas imports.
{ pkgs, rust-overlay }:
let
  lean = pkgs.stdenv.mkDerivation {
    pname = "lean";
    version = "4.38.0-rc2";
    src = pkgs.fetchurl {
      url = "https://github.com/leanprover/lean4/releases/download/v4.38.0-rc2/lean-4.38.0-rc2-linux_aarch64.tar.zst";
      hash = "sha256-6sCserihfxmDWrjYk+LgIwMj+yLJjMh/TtM7k/gOmig=";
    };
    nativeBuildInputs = [
      pkgs.autoPatchelfHook
      pkgs.zstd
    ];
    buildInputs = [ pkgs.stdenv.cc.cc.lib ];
    # Without the bundled compiler for C.
    installPhase = ''
      rm -rf bin/clang bin/ld.lld bin/llvm-ar lib/clang lib/glibc lib/libLLVM* lib/libclang* include/clang
      cp -r . $out
    '';
    dontStrip = true;
  };

  release = "https://github.com/AeneasVerif/aeneas/releases/download/nightly-2026.12.28-f06cd91";

  # Charon is a driver of the compiler with which it was built.
  rust = (rust-overlay.lib.mkRustBin { } pkgs).nightly."2026-11-25".minimal.override {
    extensions = [
      "rustc-dev"
      "llvm-tools"
      "miri"
      "rust-src"
    ];
  };

  # The standard library with the bodies of its functions, as Charon's flake builds it.
  sysroot = pkgs.runCommand "charon-sysroot" { nativeBuildInputs = [ rust ]; } ''
    export HOME=$PWD CARGO_HOME=$PWD
    cat > config.toml <<END
    [source.crates-io]
    replace-with = "vendored-sources"
    [source.vendored-sources]
    directory = "${rust}/lib/rustlib/src/rust/library/vendor"
    END
    cp -r "$(cargo miri setup --print-sysroot)" $out
  '';

  aeneas = pkgs.stdenv.mkDerivation {
    pname = "aeneas";
    version = "2026.12.28";
    src = pkgs.fetchurl {
      url = "${release}/aeneas-linux-aarch64.tar.gz";
      hash = "sha256-hx5lJI3PiVIjVHcBo6krZpDhRNeeIwAkZ1+JJdhX8xE=";
    };
    sourceRoot = ".";
    nativeBuildInputs = [
      pkgs.autoPatchelfHook
      pkgs.makeWrapper
    ];
    buildInputs = [
      pkgs.stdenv.cc.cc.lib
      rust
    ];
    installPhase = ''
      install -Dt $out/bin aeneas charon charon-driver
      cp -r backends/lean $out/lean
      # Charon uses the `cargo` and `rustc` of its environment instead of rustup's.
      wrapProgram $out/bin/charon --set CHARON_TOOLCHAIN_IS_IN_PATH 1 \
        --set CHARON_MIRI_SYSROOTS ${sysroot} --prefix PATH : ${rust}/bin
    '';
  };

  # The library of Aeneas for Lean, compiled.
  library = pkgs.runCommand "aeneas-library" {
    src = pkgs.fetchurl {
      url = "${release}/lean-build-aeneas-aarch64-unknown-linux-gnu.tar.gz";
      hash = "sha256-stFQeiIjDk9nbBQU8ZFQPZ1kWZ4RF2emVSaltwXD37s=";
    };
  } "mkdir $out && tar xzf $src -C $out --strip-components=3 ./lib/lean";

  # The compiled modules that Aeneas imports, and what they import, from Mathlib's cache.
  mathlib = pkgs.stdenv.mkDerivation {
    name = "mathlib-for-aeneas";
    nativeBuildInputs = [
      lean
      pkgs.cacert
      pkgs.curl
      pkgs.git
    ];
    buildCommand = ''
      export HOME=$PWD LEAN_CC=cc
      modules=$(grep -rhoP '^\s*(public )?(meta )?import (all )?\K(Mathlib|Batteries)[\w.]*' --include='*.lean' ${aeneas}/lean | sort -u)
      git clone --quiet --depth 1 --branch v4.38.0-rc2 https://github.com/leanprover-community/mathlib4
      cd mathlib4
      test "$(git rev-parse HEAD)" = 3b556f815b813d7d43e156c4ffc2c07abb413ce0
      lake exe cache get $modules
      mkdir $out
      for library in .lake/build/lib/lean .lake/packages/*/.lake/build/lib/lean; do
        (cd $library && find . -name '*.olean*' -o -name '*.ir*' | grep -vE '\.(hash|trace)$' | xargs -r -d '\n' cp --parents -t $out)
      done
      rm -rf $out/Cache*
    '';
    outputHashMode = "recursive";
    outputHash = "sha256-Mkyza0FTk7efjWqcZkWcbgtbF7JbS9Jsyc6dBGnotvU=";
  };
in
{
  inherit aeneas;
  # Lean and Lake search modules beside their own files, so these are copies.
  lean = pkgs.symlinkJoin {
    name = "lean-with-aeneas";
    paths = [ lean ];
    postBuild = ''
      cp --remove-destination ${lean}/bin/* $out/bin
      cp -rs --no-preserve=mode ${library}/. ${mathlib}/. $out/lib/lean
    '';
  };
}
