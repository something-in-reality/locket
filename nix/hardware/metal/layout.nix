# The one disk layout: repart.d partition sections, read by the image that
# writes the disk and by the machine that mounts it, so the two cannot drift.
# The ESP is fixed at 1 GiB — generations land in it from the first converge
# onward — and pool comes last and unbounded, so it is the one repart grows
# into whatever disk the machine turns out to have.
rec {
  esp = {
    Type = "esp";
    Format = "vfat";
    Label = "esp";
    SizeMinBytes = "1G";
    SizeMaxBytes = "1G";
  };

  pool = {
    Type = "linux-generic";
    Format = "ext4";
    Label = "pool";
    # The bind sources: stage 1 mounts over these before anything could create
    # them, and a pool repart has just formatted holds nothing at all. The
    # enroll system's store overlay needs two more — nixpkgs' overlayfs module
    # creates its own upperdir and workdir, ordered before the mount.
    MakeDirectories = "/nix/var /persist";
  };

  # repart reads its definitions in file-name order, and matches them against
  # what the disk already carries in that same order.
  partitions = {
    "10-esp" = esp;
    "20-pool" = pool;
  };
}
