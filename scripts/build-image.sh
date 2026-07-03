#!/bin/sh
# One-shot foreign-arch image build: registers qemu binfmt for the target,
# builds the cluster's enroll ISO from the remote data repo (remote is truth),
# unregisters. Dies when the builder becomes a cluster fact.
set -eu

cluster=${1:?usage: build-image.sh <cluster> [system]}
system=${2:-x86_64-linux}

case $system in
x86_64-linux)
	arch=x86_64
	magic='\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00'
	mask='\xff\xff\xff\xff\xff\xfe\xfe\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff'
	;;
*)
	echo "no binfmt recipe for $system" >&2
	exit 1
	;;
esac

if [ "$(uname -m)-linux" != "$system" ] && [ ! -e "/proc/sys/fs/binfmt_misc/qemu-$arch" ]; then
	if [ ! -f /proc/sys/fs/binfmt_misc/register ]; then
		sudo mount -t binfmt_misc binfmt_misc /proc/sys/fs/binfmt_misc
	fi
	qemu="$(nix build --no-link --print-out-paths nixpkgs#qemu-user)/bin/qemu-$arch"
	# F: the kernel opens the interpreter at registration, so sandboxed
	# builds can exec it without the store mounted at its path.
	printf ':qemu-%s:M::%s:%s:%s:F' "$arch" "$magic" "$mask" "$qemu" |
		sudo tee /proc/sys/fs/binfmt_misc/register >/dev/null
	trap 'echo -1 | sudo tee "/proc/sys/fs/binfmt_misc/qemu-'"$arch"'" >/dev/null' EXIT
fi

# Bounds match palm's: this box is a degenerate builder, not a build farm.
nix build --impure \
	--option extra-platforms "$system" \
	--max-jobs 2 --cores 4 \
	--out-link "enroll-$cluster-$system" \
	--expr "
	  let infra = builtins.getFlake \"github:012-dev/infra\"; in
	  infra.lib.enrollImage
	    (builtins.fromJSON (builtins.readFile \"\${infra}/clusters/$cluster/cluster.lock\"))
	    \"$system\"
	"

echo "image -> $(readlink -f "enroll-$cluster-$system")/iso/"
