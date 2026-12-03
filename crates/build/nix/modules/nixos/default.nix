# The modules of every NixOS host, which compose imports with what they take of the composition:
# locket's flake `self`, the host's `configuration`, and `source`, the store copy of each of its
# parts and files. A guest's own modules, guest.nix and the hypervisor's, compose imports for a
# guest alone.
{
  self,
  configuration,
  source,
}:
{
  imports = [
    self.inputs.hjem.nixosModules.default
    (import ../locket.nix { inherit self; })
    (import ../files.nix { inherit source; })
    (import ../configuration-json.nix { inherit self configuration source; })
    ./boot.nix
    ./filesystem.nix
    ./image.nix
    ./locket.nix
    ./sshd.nix
    (import ./secrets.nix { inherit configuration; })
    ./accounts.nix
    ./gateway.nix
    ./configuration.nix
  ];
}
