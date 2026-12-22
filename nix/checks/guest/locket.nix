# A locket of a Mac, `mac`, and its guest, `vm`, which the Mac's hypervisor runs, and of a Mac with no
# primary user, `other`.
{
  name = "guest";

  hosts.mac = {
    platform = "aarch64-darwin";
    modules = [ "base" ];
  };

  hosts.other.platform = "aarch64-darwin";

  hosts.vm = {
    platform = "aarch64-linux";
    machine.hypervisor = {
      host = "mac";
      memory = "4GiB";
      disk = "20GiB";
    };
  };
}
