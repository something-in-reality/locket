# The checks `nix flake check` builds, the build gate: clippy and the workspace's tests, through
# crane, the dependency graph's bans, and the formatting.
{ ... }:
{
  perSystem =
    {
      pkgs,
      workspace,
      ...
    }:
    let
      inherit (workspace) craneLib commonArgs args;

      # The programs the tests run, and the certificate roots a TLS client reads as it is built:
      # Compute's SDK refuses to build its client where the machine has none, as in the sandbox.
      tools = [
        pkgs.nix
        pkgs.procps
        pkgs.cacert
      ];
    in
    {
      checks = {
        # Clippy on every target, its warnings denied.
        clippy = craneLib.cargoClippy (
          args
          // {
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          }
        );
        # The dependency graph deny.toml bans from: no ring.
        deny = craneLib.cargoDeny (
          commonArgs
          // {
            cargoDenyChecks = "bans";
          }
        );
        # Every test of the workspace, the compile-fail tests among them, then its doctests, which
        # reuse the libraries the tests built.
        tests = craneLib.cargoNextest (
          args
          // {
            cargoNextestExtraArgs = "--no-tests=pass --ignore-default-filter --no-fail-fast";
            postCheck = "cargoWithProfile test --locked --doc";
            nativeBuildInputs = args.nativeBuildInputs ++ tools;
          }
        );
      };
    };
}
