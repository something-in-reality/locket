# locket.port: the UDP port the host's endpoint binds, which the kernel's service passes to
# `locket-kernel --port`, and which the edge's firewall admits (modules/locket.nix).
{ lib, ... }:
{
  options.locket.port = lib.mkOption {
    type = lib.types.port;
    readOnly = true;
    default = 23566;
    description = "The UDP port the host's endpoint binds.";
  };
}
