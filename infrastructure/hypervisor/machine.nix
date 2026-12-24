# A machine of a Mac's hypervisor, `hosts.<host>.hypervisor`: a guest that a Mac of the locket runs, which
# runs Linux as its Mac runs macOS, on Arm. Every other key of the guest's `config.toml` is its user's to
# write on the Mac.
{ config, lib, ... }:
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

    made = mkOption {
      internal = true;
      readOnly = true;
      default = {
        platform = "aarch64-linux";
        place = config.host;
        settings = { inherit (config) memory disk; };
      };
    };
  };
}
