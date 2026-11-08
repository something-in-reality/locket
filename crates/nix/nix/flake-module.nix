# nix's test needs: the nix binary, whose daemon serves the stores the tests add to, folded into the
# nextest sandbox and the dev shell both.
{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      workspace.tools = [ pkgs.nix ];
    };
}
