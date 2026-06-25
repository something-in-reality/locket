# Account interpreter: a users/<name> feature's default.nix carries
# `user = {…}`, the account declaration. palm enumerates it as an account
# (never as a config module); this renders it into the module system.
{ lib, root }:
account:
{ pkgs, ... }:
let
  decl = import (root + "/${account.module}");
  cfg = decl.user or { };
  shell = lib.optionalAttrs (cfg ? shell) { shell = pkgs.${cfg.shell}; };
in
{
  users.users.${account.name} =
    builtins.removeAttrs cfg [ "shell" ]
    // shell
    // lib.optionalAttrs (account.name != "root") { isNormalUser = true; };
}
# declaring a shell implies enabling it — the account carries its program
// lib.optionalAttrs (cfg ? shell) { programs.${cfg.shell}.enable = true; }
