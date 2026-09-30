# The builder host's build needs: nix itself, folded into the nextest sandbox
# and the dev shell both, so the toolchain carries the binary the builder
# drives.
{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      workspace.tools = [ pkgs.nix ];
    };
}
