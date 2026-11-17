# belmont's flake outputs: the operator's command, carrying its own pin: the flake's revision when
# the tree is clean, and the source's store path and NAR hash always.
{ self, ... }:
{
  hostPackages.belmont =
    { craneLib, args, ... }:
    craneLib.buildPackage (
      args
      // {
        pname = "belmont";
        cargoExtraArgs = "-p belmont";
        doCheck = false;
        BELMONT_SOURCE = self.outPath;
        BELMONT_NAR_HASH = self.narHash;
      }
      // (if self ? rev then { BELMONT_REVISION = self.rev; } else { })
    );
}
