# The core's modules of every NixOS host, which compose imports with what they take of the
# composition: locket's flake `self` and `source`, the store copy of each part and file.
{ self, source }:
{
  imports = [
    self.inputs.hjem.nixosModules.default
    self.inputs.impermanence.nixosModules.default
    (import ../locket.nix { inherit self; })
    (import ../files.nix { inherit source; })
    (import ../configuration-json.nix { inherit source; })
    (import ../builder.nix { inherit self; })
    ./builder.nix
    ./boot.nix
    ./daemon.nix
    ./filesystem.nix
    ./host.nix
    ./image.nix
    ./persistence.nix
    ./secrets.nix
    ./sshd.nix
  ];
}
