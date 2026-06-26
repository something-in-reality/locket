# Config-module router. palm records each config module as a subpath into the
# pinned feature tree; compose imports the real `.nix` and hands the value here,
# which routes the class-prefixed fragments it carries (system. = every OS,
# nixos. = Linux). A fragment may itself be a module function. No text is
# interpreted — the inlined-text interpreter is gone.
{ lib }:
let
  classes = [
    "system"
    "nixos"
  ];
in
raw:
{ pkgs, ... }@args:
let
  v = if lib.isFunction raw then raw args else raw;
  route = frag: if lib.isFunction frag then frag args else frag;
  routed = lib.recursiveUpdate (route (v.system or { })) (route (v.nixos or { }));
  unclassed = lib.filter (k: !(lib.elem k classes)) (lib.attrNames v);
in
if unclassed != [ ] then
  throw "a module has unclassed keys (${
    lib.concatStringsSep ", " unclassed
  }) — fragments are system./nixos."
else
  routed
