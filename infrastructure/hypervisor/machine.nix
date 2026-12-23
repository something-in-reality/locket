# A machine of a Mac's hypervisor, `hosts.<host>.machine.hypervisor`: a guest that a Mac of the
# locket runs. Every other key of the guest's `config.toml` is its user's to write on the Mac.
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
