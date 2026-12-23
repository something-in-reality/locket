#!/usr/bin/env bash
# A component of a Cargo workspace built for wasm32-wasip3, as the release, an app's flake and the
# gate build and lay it out.
#
#   component.sh crates
#       Prints each component's crate directory in the workspace: each folder of the tree, or of
#       one of its folders, that has a `component.toml`.
#   component.sh packages <crate>[#<name>]...
#       Prints cargo's `-p` of the package of each crate directory, by its path:
#       `-p path+file://<directory>[#<name>]`, the name being the directory's own where none is
#       given. A path names the workspace's package where a crate of the registry has its name.
#   component.sh layout <built> <name> <crate> <into>
#       Lays out the package `name` of the crate directory `crate`, built for wasm32-wasip3 into the
#       directory `built`, at `into`: `component.wasm`, and the crate's `world.wit` and its
#       `component.toml` where it has one, in place of what `into` held.
set -euo pipefail

case "${1-}" in
  crates)
    shopt -s nullglob
    dirname */component.toml */*/component.toml
    ;;
  packages)
    shift
    for crate in "$@"; do
      directory=${crate%%#*}
      printf -- '-p path+file://%s%s ' "$(realpath "$directory")" "${crate#"$directory"}"
    done
    ;;
  layout)
    [ $# -eq 5 ] || {
      echo "usage: component.sh layout <built> <name> <crate> <into>" >&2
      exit 2
    }
    built=$2 name=$3 crate=$4 into=$5
    rm -rf "$into"
    install -D -m 0644 "$built/${name//-/_}.wasm" "$into/component.wasm"
    install -m 0644 "$crate/world.wit" "$into/"
    if [ -e "$crate/component.toml" ]; then
      install -m 0644 "$crate/component.toml" "$into/"
    fi
    ;;
  *)
    echo "usage: component.sh crates | component.sh packages <crate>[#<name>]... | component.sh layout <built> <name> <crate> <into>" >&2
    exit 2
    ;;
esac
