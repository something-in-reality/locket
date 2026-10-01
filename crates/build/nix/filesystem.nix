# Every belmont host's filesystems. The root is tmpfs, so each boot starts it empty.
{
  fileSystems."/" = {
    device = "none";
    fsType = "tmpfs";
    options = [ "mode=0755" ];
  };
}
