# A QEMU guest's devices: virtio, as nixpkgs' qemu-guest profile declares them.
{
  nixos =
    { modulesPath, ... }:
    {
      imports = [ "${modulesPath}/profiles/qemu-guest.nix" ];
    };
}
