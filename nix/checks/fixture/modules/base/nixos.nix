# The state version of a host that runs NixOS.
{ lib, ... }:
{
  system.stateVersion = lib.trivial.release;
}
