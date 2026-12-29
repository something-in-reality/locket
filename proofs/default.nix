# The proofs: `check` translates the code and checks them, and `shell` has the same tools.
{ pkgs, rust-overlay }:
let
  inherit (pkgs) lib;
  toolchain = import ./toolchain.nix { inherit pkgs rust-overlay; };
  environment = {
    nativeBuildInputs = [
      toolchain.aeneas
      toolchain.lean
    ];
  };
in
{
  check = pkgs.runCommandCC "locket-proofs" environment ''
    cp -r --no-preserve=mode ${
      lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          ../crates/protocol/src
          (lib.fileset.fileFilter (file: file.hasExt "lean" || file.hasExt "toml" || file.hasExt "sh") ./.)
        ];
      }
    } source
    export HOME=$PWD
    bash source/proofs/check.sh
    touch $out
  '';
  shell = pkgs.mkShell environment;
}
