# User router: a users/<name> feature's default.nix carries `user = {…}`, the
# user declaration. palm records the subpath; compose imports the real file and
# hands its name and value here, which renders it into the module system.
{ lib }:
name: decl:
{ pkgs, ... }:
let
  cfg = decl.user or { };
  shell = lib.optionalAttrs (cfg ? shell) { shell = pkgs.${cfg.shell}; };
in
{
  users.users.${name} =
    builtins.removeAttrs cfg [ "shell" ]
    // shell
    // lib.optionalAttrs (name != "root") { isNormalUser = true; };
}
# declaring a shell implies enabling it — the user carries its program
// lib.optionalAttrs (cfg ? shell) { programs.${cfg.shell}.enable = true; }
