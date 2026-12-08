# The flake's one check, `gate`: what nix/gate runs. The components and the examples are
# package.nix's, placed in target/wasm32-wasip3/release as their release build names them, where
# the tests load them from; then the formatting, clippy with warnings denied, and the workspace's
# tests.
{
  perSystem =
    {
      lib,
      pkgs,
      workspace,
      ...
    }:
    let
      inherit (workspace) components;
    in
    {
      checks.gate = workspace.craneLib.mkCargoDerivation (
        workspace.native
        // {
          pname = "locket-gate";
          cargoArtifacts = workspace.nativeDeps;
          nativeBuildInputs = [ pkgs.cargo-nextest ];
          env = {
            LOCKET_COMPONENTS = "${components}";
            LOCKET_IMAGES = "${pkgs.emptyDirectory}";
          };
          buildPhaseCargoCommand = ''
            mkdir -p target/wasm32-wasip3/release
            ${lib.concatMapStrings (name: ''
              install -m 0444 ${components}/${name}/component.wasm ${workspace.built name}
            '') workspace.componentNames}
            find ${components.examples} -name '*.wasm' -exec install -m 0444 -t target/wasm32-wasip3/release {} +
            cargo fmt --check
            cargo clippy --workspace --all-targets --locked -- --deny warnings
            cargo nextest run --workspace --locked --no-fail-fast
          '';
          doInstallCargoArtifacts = false;
        }
      );
    };
}
