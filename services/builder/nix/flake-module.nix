# The builder crate's test needs: its verify tests shell out to
# `nix hash path`, so the crate declares the binary and the toolchain folds
# it into the nextest sandbox and the dev shell both.
{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      workspace.tools = [ pkgs.nix ];
    };
}
