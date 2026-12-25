#!/usr/bin/env bash
# wit.sh <before> <now>: whether each interface of locket's at a version is what it was.
#
# <before> and <now> are directories of WIT as core/locket/wit is, of a release and of one after it. A caller
# and what answers it may be of the two, and only the version tells whether they fit: an interface of the same
# version is the same, and one of a later version that serves it (Cargo's caret requirement) still serves each
# caller of the one before. One that is gone needs no check, as what imports it is refused by its name.
set -euo pipefail
shopt -s nullglob
before=$1 now=$2
both=$(mktemp -d)
trap 'rm -r -- "$both"' EXIT

wasm-tools component wit "$now" --json >"$both/now.json"
wasm-tools component wit "$before" --json >"$both/before.json"
interfaces() {
  jq -r '.packages as $packages | .interfaces[] | select(.package != null and .name != null)
    | ($packages[.package].name / "@") as [$package, $version]
    | select($package | startswith("locket:")) | "\($package)/\(.name) \($version)"' "$1"
}

# Both in one directory of packages, those before with a version of their own.
mkdir "$both/wit" "$both/wit/deps"
cp "$now"/*.wit "$now"/deps/*.wit "$both/wit/deps/"
for file in "$before"/*.wit "$before"/deps/*.wit; do
  if grep -q '^package locket:' "$file"; then
    sed -E 's|(locket:[a-z-]+(/[a-z-]+)?@[0-9]+\.[0-9]+\.[0-9]+)|\1-before|g' "$file" >"$both/wit/deps/before-$(basename "$file")"
  fi
done

{
  echo 'package locket-check:versions;'
  interfaces "$both/before.json" | while read -r name version; do
    echo "world before-${name//[:\/]/-} { import $name@$version-before; }"
  done
  interfaces "$both/now.json" | while read -r name version; do
    echo "world now-${name//[:\/]/-} { import $name@$version; }"
  done
} >"$both/wit/versions.wit"

wasm-tools component wit "$both/wit" >/dev/null

serves() {
  wasm-tools component semver-check --prev "$1" --new "$2" "$both/wit"
}

failed=0
while read -r name was is; do
  world=${name//[:\/]/-}
  if ! why=$(serves "before-$world" "now-$world" 2>&1); then
    why=${why##*$'\n'}
    echo "$name@$is does not serve a caller of $was, as its version says: ${why#"${why%%[! ]*}"}"
    failed=1
  elif [ "$was" = "$is" ] && ! serves "now-$world" "before-$world" >/dev/null 2>&1; then
    echo "$name@$is is more than it was at the same version"
    failed=1
  fi
done < <(
  join <(interfaces "$both/before.json" | sort) <(interfaces "$both/now.json" | sort) |
    awk '{ split($2, was, "."); split($3, is, "."); if (was[1] == is[1]) print }'
)
exit "$failed"
