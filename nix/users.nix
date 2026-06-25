# User interpreter: a users/<name> feature's default.nix carries
# `user = {…}`, the user declaration. palm enumerates it as a user
# (never as a config module) and inlines its text; this imports the
# text and renders it into the module system.
{ lib }:
user:
{ pkgs, ... }:
let
  decl = import (builtins.toFile "user.nix" user.module);
  cfg = decl.user or { };
  shell = lib.optionalAttrs (cfg ? shell) { shell = pkgs.${cfg.shell}; };
in
{
  users.users.${user.name} =
    builtins.removeAttrs cfg [ "shell" ]
    // shell
    // lib.optionalAttrs (user.name != "root") { isNormalUser = true; };
}
# declaring a shell implies enabling it — the user carries its program
// lib.optionalAttrs (cfg ? shell) { programs.${cfg.shell}.enable = true; }
