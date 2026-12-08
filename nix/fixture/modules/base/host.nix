# The one part of the fixture locket's module `base`: a NixOS host that admits TCP port 22, and
# each class's state version.
{
  nixos =
    { lib, ... }:
    {
      networking.firewall.allowedTCPPorts = [ 22 ];
      system.stateVersion = lib.trivial.release;
    };
  darwin.system.stateVersion = 6;
}
