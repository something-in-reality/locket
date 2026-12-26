# `lib.mkApp`: the outputs of the flake of an app, whose package `default` is its component.
#
# `src` is a Cargo package with a world in `wit/`. The build and the development shell supply the interfaces of Locket
# in `wit/deps`.
{ each, craneFor }:
{ src }:
let
  wit = ../wit;
in
{
  packages = each (pkgs: {
    default = (craneFor pkgs).buildPackage {
      inherit src;
      strictDeps = true;
      postPatch = ''
        mkdir -p wit
        rm -rf wit/deps
        cp -r ${wit} wit/deps
      '';
      env.CARGO_BUILD_TARGET = "wasm32-wasip3";
      doCheck = false;
      installPhaseCommand = "cp target/wasm32-wasip3/release/*.wasm $out";
    };
  });
  devShells = each (pkgs: {
    default = (craneFor pkgs).devShell {
      shellHook = "[ -e wit/deps ] || ln -sfn ${wit} wit/deps";
    };
  });
}
