# The evaluation of the packages needs nothing but the sources in `flake.lock`, which a store can have. A build has no
# network, so a Git dependency of Cargo without a hash in `outputHashes` is an error here.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  sources = input: [ "${input}" ] ++ lib.concatMap sources (lib.attrValues (input.inputs or { }));
in
pkgs.runCommand "sources" { nativeBuildInputs = [ pkgs.nix ]; } ''
  export HOME=$PWD NIX_CONFIG="experimental-features = nix-command flakes"
  export NIX_REMOTE="local?root=$PWD/machine&state=$PWD/state&log=$PWD/log"
  for source in ${toString (lib.unique (sources self))}; do
    nix store add --offline --name source $source > /dev/null
  done
  for package in ${toString (lib.attrNames self.packages.${pkgs.stdenv.hostPlatform.system})}; do
    nix eval --offline --raw path:${self}#packages.${pkgs.stdenv.hostPlatform.system}.$package.drvPath
  done > $out
''
