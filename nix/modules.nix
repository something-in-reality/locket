# Config-module interpreter. palm inlined every module as text and resolved a
# bare package marker to its install fragment, so this never reads the repo and
# never branches on a module's kind: it imports the text and routes the
# class-prefixed fragments it carries (system. = every OS, nixos. = Linux). A
# fragment may itself be a module function.
{ lib }:
let
  classes = [
    "system"
    "nixos"
  ];
in
text:
{ pkgs, ... }@args:
let
  raw = import (builtins.toFile "module.nix" text);
  v = if lib.isFunction raw then raw args else raw;
  route = frag: if lib.isFunction frag then frag args else frag;
  routed = lib.recursiveUpdate (route (v.system or { })) (route (v.nixos or { }));
  unclassed = lib.filter (k: !(lib.elem k classes)) (lib.attrNames v);
in
if unclassed != [ ] then
  throw "a module has unclassed keys (${
    lib.concatStringsSep ", " unclassed
  }) — fragments are system./nixos.; saw: ${builtins.substring 0 80 text}"
else
  routed
