# apps' flake outputs: each app's component, built from the workspace under apps/ for
# wasm32-wasip3, as a package whose output is its one `.wasm` file (`packages.<system>.status`);
# and the components the crate's tests serve, as one directory in BELMONT_APPS_COMPONENTS, in the
# nextest sandbox and the dev shell both.
{ ... }:
{
  perSystem =
    {
      craneLib,
      lib,
      pkgs,
      ...
    }:
    let
      root = ../../..;
      # The apps' workspace and the WIT its crates read, at their paths in the repository.
      src = lib.fileset.toSource {
        inherit root;
        fileset = lib.fileset.difference (lib.fileset.unions [
          (root + "/apps")
          ../wit
        ]) (lib.fileset.maybeMissing (root + "/apps/target"));
      };
      args = {
        inherit src;
        pname = "belmont-apps";
        version = "0.41.0";
        cargoLock = root + "/apps/Cargo.lock";
        cargoToml = root + "/apps/Cargo.toml";
        postUnpack = ''
          cd $sourceRoot/apps
          sourceRoot="."
        '';
        strictDeps = true;
        doCheck = false;
        CARGO_BUILD_TARGET = "wasm32-wasip3";
      };
      cargoArtifacts = craneLib.buildDepsOnly args;
      # The component of the apps' workspace member `name`.
      component =
        name:
        craneLib.buildPackage (
          args
          // {
            inherit cargoArtifacts;
            pname = name;
            cargoExtraArgs = "--package ${name}";
            installPhaseCommand = ''
              install -Dm444 target/wasm32-wasip3/release/${name}.wasm $out
            '';
          }
        );
      components = pkgs.linkFarm "belmont-apps-components" (
        map
          (name: {
            name = "${name}.wasm";
            path = component name;
          })
          [
            "status"
            "topics"
            "filesystem"
          ]
      );
    in
    {
      packages.status = component "status";
      workspace.env.BELMONT_APPS_COMPONENTS = "${components}";
    };
}
