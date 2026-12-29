# `lib.mkApp`: the outputs of the flake of an app, whose package `default` is its component, and whose package `browser`
# has the files with which a page shows it (RFC 0006).
#
# `src` is a Cargo package with a world in `wit/`. The build and the development shell supply the interfaces of Locket
# in `wit/deps`.
{ each, craneFor }:
{ src }:
let
  wit = ../wit;
in
{
  packages = each (pkgs: rec {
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
    browser =
      let
        inherit ((craneFor pkgs).crateNameFromCargoToml { inherit src; }) pname;
        modules = pkgs.importNpmLock.buildNodeModules {
          npmRoot = ../browser;
          inherit (pkgs) nodejs;
          derivationArgs.npmFlags = [ "--ignore-scripts" ];
        };
      in
      pkgs.runCommand "${pname}-browser"
        {
          nativeBuildInputs = [
            pkgs.esbuild
            pkgs.nodejs
          ];
        }
        ''
          cp ${../browser}/* .
          ln -s ${modules}/node_modules .
          node transpile.js ${default} ${pname}
          bundle="esbuild --bundle --minify --format=esm"
          $bundle element.js --outfile=$out/locket-app.js
          $bundle worker.js --alias:component=./component/${pname}.js --outfile=$out/${pname}.js
          cp component/*.wasm $out
        '';
  });
  devShells = each (pkgs: {
    default = (craneFor pkgs).devShell {
      shellHook = "[ -e wit/deps ] || ln -sfn ${wit} wit/deps";
    };
  });
}
