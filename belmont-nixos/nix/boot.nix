# The boot contract, parameterised by the lock's placement. One image format
# means one story: every host boots UEFI through systemd-boot, runs the
# systemd initrd — it imports the ESP credential systemd-stub packs for the
# daemon (default.nix spells the chain), and it is where repart instantiates
# the layout on first boot (pool.nix) — and logs to a serial console from
# the kernel's first line. What a placement decides is the machine's edges:
# which consoles, and which storage drivers the initrd carries beyond
# nixpkgs' default set.
{ placement }:
{ pkgs, ... }:
let
  metal = placement == "metal";
in
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;
  boot.initrd.systemd.enable = true;

  # Metal's first boot is never invisible: the kernel logs to the display
  # and the platform serial port both; serial last, so a headless bench owns
  # /dev/console. A cloud guest is headless by construction, so the serial
  # port is the console — the one the instance's own metadata enables
  # (`policy::SERIAL_ENABLE`) and the only out-of-band access when the mesh
  # is down. The parameter is part of the UKI's cmdline, which is
  # what a GCE serial log shows.
  boot.kernelParams =
    if metal then
      [
        "console=tty0"
        (if pkgs.stdenv.hostPlatform.isAarch64 then "console=ttyAMA0,115200" else "console=ttyS0,115200")
      ]
    else
      [ "console=ttyS0,115200" ];

  # boot.initrd.includeDefaultModules already carries SATA, NVMe, SCSI and
  # USB HID; these are the storage drivers outside it. Virtio block is carried
  # both placements. Metal adds USB mass storage; a cloud platform presents
  # its persistent disk over virtio_scsi as well. No guest agent and no
  # metadata reading on either: the credential is inside the image, and the
  # machine learns nothing about itself from a provider.
  boot.initrd.availableKernelModules = [
    "virtio_blk"
    "virtio_pci"
  ]
  ++ (
    if metal then
      [
        "uas"
        "usb_storage"
      ]
    else
      [ "virtio_scsi" ]
  );
}
