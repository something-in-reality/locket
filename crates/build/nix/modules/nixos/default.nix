# The modules of every NixOS host, which compose imports with what they take of the composition:
# locket's flake `self`, the host's `configuration`, `source`, the store copy of each of its
# parts and files, and `systems`, the locket's systems by host name. A guest's own modules, guest.nix and the hypervisor's, compose imports for a
# guest alone.
{
  self,
  configuration,
  source,
  systems,
}:
{
  imports = [
    self.inputs.hjem.nixosModules.default
    self.inputs.impermanence.nixosModules.default
    (import ../locket.nix { inherit self; })
    (import ../files.nix { inherit source; })
    (import ../configuration-json.nix { inherit self configuration source; })
    ../apps.nix
    ./boot.nix
    ./filesystem.nix
    ./persistence.nix
    ./image.nix
    ./locket.nix
    ./sshd.nix
    (import ./secrets.nix { inherit configuration; })
    ./accounts.nix
    (import ./gateway.nix { inherit configuration systems; })
    ./configuration.nix
  ];
}
