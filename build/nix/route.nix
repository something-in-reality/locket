# The reading rule for a fragment in the data repo: a fragment states its
# class halves — system. (every OS) and nixos. (Linux) — and both are returned
# as imports, so the module system merges them: lists concatenate and
# mkIf/mkForce keep the priority they were written with. The tree walk itself
# happens once, in Rust, and reaches here as the spec's module list.
{
  # Route a fragment's class halves. Unclassed keys fail loudly, by name.
  classed =
    raw:
    { lib, ... }@args:
    let
      apply = frag: if lib.isFunction frag then frag args else frag;
      unclassed = lib.subtractLists [
        "system"
        "nixos"
      ] (lib.attrNames raw);
    in
    if unclassed != [ ] then
      throw "a module has unclassed keys (${lib.concatStringsSep ", " unclassed}) — fragments are system./nixos."
    else
      {
        imports = [
          (apply (raw.system or { }))
          (apply (raw.nixos or { }))
        ];
      };
}
