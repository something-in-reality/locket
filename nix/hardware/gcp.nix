# The GCE guest. One carrier means this is very nearly the metal profile: the
# firmware is UEFI, systemd-stub reads the credential out of the same ESP, and
# `pool.nix` mounts the same layout from the same lock — the boot disk is
# simply larger than the image, which is the state repart already grows into.
#
# What is here is what a virtual machine on this platform adds: virtio disks,
# and a kernel that speaks on the serial port. No guest agent and no metadata
# reading — the credential is inside the image, and the machine learns nothing
# about itself from the provider.
{ ... }:
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;
  # The systemd initrd: it imports the ESP credential systemd-stub packs for
  # the daemon, and it is where repart instantiates the layout on first boot.
  boot.initrd.systemd.enable = true;
  # Headless, so the serial port is the console rather than one of two. It is
  # the console the instance's own metadata enables (`policy::SERIAL_ENABLE`)
  # and the only door the design leaves open when the mesh is what broke, so
  # the kernel has to be on it from the first line of boot — this parameter
  # rides the UKI's cmdline, which is what a GCE serial log shows.
  boot.kernelParams = [ "console=ttyS0,115200" ];
  # The platform presents its persistent disk over virtio; `virtio_scsi` is
  # outside boot.initrd.includeDefaultModules, which already carries NVMe and
  # plain SCSI.
  boot.initrd.availableKernelModules = [
    "virtio_blk"
    "virtio_pci"
    "virtio_scsi"
  ];
}
