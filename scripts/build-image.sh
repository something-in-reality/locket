#!/bin/sh
# Build the enroll ISO from the remote data repo — remote is truth, even for
# images. One image per architecture; every cluster fact arrives on the
# enrollment medium. Foreign-arch builds assume the host declares emulation
# (the builder feature). Dies when the builder becomes a cluster fact.
set -eu

system=${1:-x86_64-linux}
out="$(dirname "$0")/../images/$system"

# Bounds match palm's: this box is a degenerate builder, not a build farm.
nix build --impure --refresh \
	--max-jobs 2 --cores 4 \
	--out-link "$out" \
	--expr "
	  let infra = builtins.getFlake \"github:012-dev/infra\"; in
	  infra.lib.enrollImage { for = \"$system\"; on = builtins.currentSystem; }
	"

echo "image -> $(readlink -f "$out")/iso/"
