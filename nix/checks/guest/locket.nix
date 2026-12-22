# A locket of a Mac, `mac`, and its guest, `vm`, which the Mac's hypervisor makes and runs.
{
  name = "guest";

  hosts.mac.platform = "aarch64-darwin";

  hosts.vm = {
    platform = "aarch64-linux";
    machine.hypervisor = {
      host = "mac";
      memory = "4GiB";
      disk = "20GiB";
    };
  };
}
