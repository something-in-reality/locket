# Config-module interpreter. palm classified every module before it reached
# here, so this never reads a module's contents:
#   { kind = "package"; name; }  installs pkgs.<name> — a bare module, named
#     for its file (or parent dir when it is default.nix).
#   { kind = "import"; path; }    imports the path and routes its
#     class-prefixed fragments (system. = every OS, nixos. = Linux); a
#     fragment may itself be a module function.
{ lib, root }:
let
  classes = [
    "system"
    "nixos"
  ];
in
module:
{ pkgs, ... }@args:
if module.kind == "package" then
  { environment.systemPackages = [ pkgs.${module.name} ]; }
else
  let
    raw = import (root + "/${module.path}");
    v = if lib.isFunction raw then raw args else raw;
    route = frag: if lib.isFunction frag then frag args else frag;
    routed = lib.recursiveUpdate (route (v.system or { })) (route (v.nixos or { }));
    unclassed = lib.filter (k: !(lib.elem k classes)) (lib.attrNames v);
  in
  if unclassed != [ ] then
    throw "module ${module.path}: unclassed keys (${lib.concatStringsSep ", " unclassed}) — fragments are system./nixos."
  else
    routed
