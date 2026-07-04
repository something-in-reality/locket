#!/bin/sh
# Build a cluster's enroll ISO from the remote data repo — remote is truth,
# even for images. Foreign-arch builds assume the host declares emulation
# (the builder feature); imperative binfmt is a proven foot-gun. Dies when
# the builder becomes a cluster fact.
set -eu

cluster=${1:?usage: build-image.sh <cluster> [system]}
system=${2:-x86_64-linux}

# Bounds match palm's: this box is a degenerate builder, not a build farm.
nix build --impure --refresh \
	--max-jobs 2 --cores 4 \
	--out-link "enroll-$cluster-$system" \
	--expr "
	  let infra = builtins.getFlake \"github:012-dev/infra\"; in
	  infra.lib.enrollImage
	    (builtins.fromJSON (builtins.readFile \"\${infra}/clusters/$cluster/cluster.lock\"))
	    { for = \"$system\"; on = builtins.currentSystem; }
	"

echo "image -> $(readlink -f "enroll-$cluster-$system")/iso/"
