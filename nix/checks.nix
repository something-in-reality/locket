# The flake's one check, `gate`: what nix/gate runs. The components are package.nix's, placed in
# target/wasm32-wasip3/release as their release build names them, where the tests load them from;
# then the formatting, clippy with warnings denied, and the workspace's tests.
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
          env.LOCKET_COMPONENTS = "${components}";
          buildPhaseCargoCommand = ''
            ${lib.concatMapStrings (name: ''
              install -D -m 0444 ${components}/${name}/${name}.wasm \
                target/wasm32-wasip3/release/${lib.replaceStrings [ "-" ] [ "_" ] name}.wasm
            '') workspace.names}
            cargo fmt --check
            cargo clippy --workspace --all-targets --locked -- --deny warnings
            cargo nextest run --workspace --locked --no-fail-fast
          '';
          doInstallCargoArtifacts = false;
        }
      );
    };
}
