# The sealed file `key`, read by the unit `missing`, which no module defines.
{
  nixos =
    { lib, ... }:
    {
      system.stateVersion = lib.trivial.release;
      locket.secrets.services.missing.key = true;
    };
}
