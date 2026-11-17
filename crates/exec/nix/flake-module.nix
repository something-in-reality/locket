# exec's flake outputs: the NixOS module the host's module imports, and, on Linux, shpool 0.11.7
# in the nextest sandbox and the dev shell, where the session tests run their own daemon.
{ ... }:
{
  perSystem =
    { pkgs, lib, ... }:
    {
      workspace.tools = lib.optionals pkgs.stdenv.hostPlatform.isLinux [
        (pkgs.callPackage ./shpool.nix { })
      ];
    };

  flake.nixosModules.exec = ./module.nix;
}
