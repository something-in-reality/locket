# The core's modules of every darwin host, which compose imports with what they take of the
# composition: locket's flake `self` and `source`, the store copy of each part and file.
{ self, source }:
{
  imports = [
    self.inputs.hjem.darwinModules.default
    (import ../locket.nix { inherit self; })
    (import ../files.nix { inherit source; })
    (import ../configuration-json.nix { inherit source; })
    (import ../builder.nix { inherit self; })
    (import ./daemon.nix { inherit self; })
    ./builder.nix
    ./host.nix
  ];
}
