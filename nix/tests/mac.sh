#!/bin/bash
# Tests on a Mac what a build and Linux can't. It writes to the Nix store and to a temporary directory, whose path it prints.
#
#   nix/tests/mac.sh           the launcher, the systems, the tests of the crates and `locket secret seal`
#   nix/tests/mac.sh access    whether the launcher has Full Disk Access, by a job of launchd that it removes again
set -euo pipefail
repository=$(cd "$(dirname "$0")/../.." && pwd)
folder=$(mktemp -d "${TMPDIR:-/tmp}/locket.XXXXXX")
echo "the outputs are in $folder"
cd "$folder"

check() {
  if [ "$2" = "$3" ]; then echo "ok: $1"; else echo "failed: $1: $2 instead of $3"; exit 1; fi
}
build() {
  nix --extra-experimental-features 'nix-command flakes' build "$@"
}
status() {
  "$@" > /dev/null 2>&1 && echo 0 || echo $?
}

# r[macos.launcher]
build --out-link launcher "$repository#launcher"
launcher=$(readlink launcher)/bin/Locket
check "the path of the launcher" "$launcher" /nix/store/hnnci4l8zkipqq4a1zsj6lv6xifaaf5a-locket-launcher/bin/Locket
check "another build of the launcher has the same bytes" "$(status build --rebuild --no-link "$repository#launcher")" 0
check "the launcher has a signature without a certificate" \
  "$(codesign --display --verbose "$launcher" 2>&1 | grep -c 'Signature=adhoc')" 1

if [ "${1:-}" = access ]; then
  name=org.example.locket-access
  # Without the permission, not even its owner reads this file.
  cat > "$name.plist" << END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$name</string>
  <key>RunAtLoad</key><true/>
  <key>ProgramArguments</key><array>
    <string>$launcher</string><string>/bin/sh</string><string>-c</string>
    <string>head -c 1 "\$HOME/Library/Application Support/com.apple.TCC/TCC.db" > /dev/null; echo \$? > "$folder/access+"; mv "$folder/access+" "$folder/access"</string>
  </array>
</dict></plist>
END
  launchctl bootstrap "gui/$UID" "$folder/$name.plist"
  for _ in $(seq 20); do if [ -e access ]; then break; fi; sleep 1; done
  launchctl bootout "gui/$UID/$name"
  check "a job of the launcher reads a protected file" "$(cat access)" 0
  exit
fi

check "the launcher exits as its command" "$(status "$launcher" /bin/sh -c 'exit 7')" 7
"$launcher" /bin/sh -c 'trap "exit 9" TERM; touch started; while :; do sleep 1; done' &
until [ -e started ]; do sleep 1; done
kill -TERM $!
wait $! && code=0 || code=$?
check "the launcher sends SIGTERM to its command" "$code" 9

build --out-link first-system "$repository#first-system"
check "the first system has the daemon" \
  "$(grep -c "$launcher" first-system/Library/LaunchDaemons/org.nixos.locket-switch.plist)" 1
build --print-build-logs --out-link test "$repository#checks.aarch64-darwin.test"
echo "ok: the tests of the crates"

build --out-link locket "$repository"
export XDG_CONFIG_HOME=$folder
./locket/bin/locket key > /dev/null
(sleep 2; echo typed) | script -q /dev/null ./locket/bin/locket secret seal typed.secret > /dev/null
check "a secret that is typed ends at Enter" "$(./locket/bin/locket secret read typed.secret | xxd -p)" 7479706564
