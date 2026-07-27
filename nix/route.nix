# Route a feature's class fragments: system. (every OS), nixos. (Linux).
# Unclassed keys fail loudly, by name. Both halves are returned as imports, so
# the module system merges them — lists concatenate and mkIf/mkForce keep the
# priority they were written with.
{ lib }:
raw:
{ pkgs, ... }@args:
let
  apply = frag: if lib.isFunction frag then frag args else frag;
  unclassed = lib.filter (
    k:
    !(lib.elem k [
      "system"
      "nixos"
    ])
  ) (lib.attrNames raw);
in
if unclassed != [ ] then
  throw "a module has unclassed keys (${lib.concatStringsSep ", " unclassed}) — fragments are system./nixos."
else
  {
    imports = [
      (apply (raw.system or { }))
      (apply (raw.nixos or { }))
    ];
  }
