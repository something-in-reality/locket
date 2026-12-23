# A host that a person installs and that a Mac runs.
{
  hosts.server = {
    platform = "aarch64-linux";
    hypervisor = {
      host = "laptop";
      memory = "4GiB";
      disk = "20GiB";
    };
  };
}
