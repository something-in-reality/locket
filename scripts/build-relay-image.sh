#!/bin/sh
# Build the relay image from the remote data repo — remote is truth, even for
# substrate. The domain comes from [cluster.relay]; the artifact ships to a
# 012-dev/images release, whose URL the same table declares. x86_64 work rides
# a remote builder (rustc dies under emulation; image assembly wants KVM) —
# pass one as ssh://root@<addr>. Dies when the builder becomes a cluster fact.
set -eu

builder_addr=${1:?usage: build-relay-image.sh <builder-addr> [system] [cluster]}
system=${2:-x86_64-linux}
cluster=${3:-dev}
out="$(dirname "$0")/../images/relay-$system"

hostkey=$(ssh-keyscan -t ed25519 "$builder_addr" 2>/dev/null | grep -v '^#' | head -1 \
	| awk '{print $2" "$3}' | tr -d '\n' | base64 -w0)

nix build --impure --refresh \
	--max-jobs 0 --cores 4 \
	--builders "ssh://root@$builder_addr?ssh-key=$HOME/.ssh/id_ed25519&base64-ssh-public-host-key=$hostkey $system - 2 1 kvm,big-parallel" \
	--out-link "$out" \
	--expr "
	  let
	    infra = builtins.getFlake \"github:012-dev/infra\";
	    manifest = builtins.fromTOML (builtins.readFile \"\${infra}/clusters/$cluster/cluster.toml\");
	  in
	  infra.lib.relayImage { inherit (manifest.cluster.relay) domain contact; for = \"$system\"; }
	"

echo "image -> $(readlink -f "$out")/"
