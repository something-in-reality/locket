# The modules of every darwin host, which compose imports with what they take of the
# composition: locket's flake `self`, the host's `configuration`, and `source`, the store copy of
# each of its parts and files.
{
  self,
  configuration,
  source,
}:
{
  imports = [
    self.inputs.hjem.darwinModules.default
    (import ../locket.nix { inherit self; })
    (import ../files.nix { inherit source; })
    (import ../configuration-json.nix { inherit self configuration source; })
    ../apps.nix
    (import ./guests.nix { inherit self; })
    (import ./locket.nix { inherit self configuration; })
    ./configuration.nix
  ];
}
