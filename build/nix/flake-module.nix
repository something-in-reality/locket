# build's flake face: the host packages composition lays over every host's
# pkgs. Each crate declares its own through `workspace.hostPackages`, and this
# publishes the union per system — what the expressions build embeds reach for
# through `builtins.getFlake`, beside the daemon's modules and the flake's own
# impermanence input.
{ withSystem, ... }:
{
  flake.lib.hostPackagesFor =
    system: withSystem system ({ config, ... }: config.workspace.hostPackages);
}
