# The devices a guest's hypervisor gives it, as options: a guest's own system states each as
# `locket.<device>`, which modules set, its hypervisor's system reads each into the guest's
# file, and a host that is no guest has none. Each applies at the guest's next start.
lib:
let
  inherit (lib) mkOption types;
in
{
  displays = mkOption {
    type = types.ints.u32;
    default = 0;
    description = "The guest's displays, each a window covering one of its hypervisor's screens; 0, headless. The hypervisor powers a guest with a display off at stop instead of saving it, so it boots at each start.";
  };
  sound = mkOption {
    type = types.bool;
    default = false;
    description = "Whether the guest has its hypervisor's speakers and microphone; the hypervisor asks macOS for the microphone when the guest starts.";
  };
}
