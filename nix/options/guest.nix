# A guest of a Mac, `hosts.<host>.machine.hypervisor`: the Mac's configuration, which lib.nix
# states as the Mac's `services.hypervisor.guests.<host>` and the Mac's hypervisor makes and runs.
# Its home and sound are the hypervisor's defaults.
{ lib, ... }:
let
  inherit (lib) mkOption types;

  size = types.strMatching "[0-9]+ ?[KMGT]iB" // {
    description = "size in a binary unit";
  };
in
{
  options = {
    host = mkOption {
      type = types.str;
      example = "laptop";
      description = "The Mac of the locket that runs the guest.";
    };

    memory = mkOption {
      type = size;
      example = "12GiB";
      description = "The guest's memory.";
    };

    disk = mkOption {
      type = size;
      example = "100GiB";
      description = "The size of the guest's disk.";
    };
  };
}
