#!/bin/bash
# Makes this Mac a host of a locket. It installs Nix if it is missing, and activates a system that has only the daemon,
# which joins the locket and switches to the system of the host.
set -euo pipefail
locket=${1:-github:something-in-reality/locket}

read -rsp "The output of \`locket key <host>\`: " credential
echo
sudo install -d -m 0700 /var/lib/locket /var/lib/locket/credential
sudo tee /var/lib/locket/credential/locket <<< "$credential" > /dev/null

PATH=$PATH:/nix/var/nix/profiles/default/bin
if ! command -v nix > /dev/null; then
  curl --proto '=https' --tlsv1.2 -fsSL https://nixos.org/nix/install | sh -s -- --daemon --yes
fi
build() {
  sudo "$(command -v nix)" --extra-experimental-features 'nix-command flakes' build "$@"
}

# macOS lets only its user give this permission.
launcher=$(build --no-link --print-out-paths "$locket#launcher")/bin/Locket
open 'x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles'
read -rp "Add \`$launcher\` to Full Disk Access, and press Enter. " < /dev/tty

build --profile /nix/var/nix/profiles/system "$locket#first-system"
sudo /nix/var/nix/profiles/system/activate
