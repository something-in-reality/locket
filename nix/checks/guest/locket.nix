# A locket of a Mac, `laptop`, and its guest, `vm`, which the Mac's hypervisor runs, and of a Mac with no
# primary user, `other`.
{
  name = "guest";

  hosts.laptop = {
    platform = "aarch64-darwin";
    modules = [ "primary" ];
  };

  hosts.other.platform = "aarch64-darwin";

  hosts.vm.hypervisor = {
    host = "laptop";
    memory = "4GiB";
    disk = "20GiB";
  };
}
