#!/usr/bin/env bash
# Shows on a Mac that `locket-trial` under launchd keeps a system that is answered, and goes back from one that is not
# answered in time, from one whose activation fails or does not end, and once it was killed or started again as by a
# restart. Two folders stand in for the systems, and a script for their activation, so it touches nothing of the
# Mac's own: it has a folder and a job of its own, and leaves nothing but two empty folders in the store. It takes
# about five minutes.
#
#   sudo bash bin/trial/probe.sh <locket's package> <the launcher's package>
set -euo pipefail

trial=$1/bin/locket-trial
launcher=$2/bin/Locket
at="/Library/Application Support/locket-probe"
label=local.locket-probe
job=/Library/LaunchDaemons/$label.plist
PATH=$(/usr/bin/readlink /run/current-system)/sw/bin:/nix/var/nix/profiles/default/bin:/usr/bin:/bin:/usr/sbin:/sbin
for program in "$trial" "$launcher"; do [ -x "$program" ] || { echo "there is no $program" >&2; exit 1; }; done
if [ -e "$at" ] || [ -e "$job" ]; then echo "$at or $job is there already" >&2; exit 1; fi

unload() { launchctl bootout system/$label 2> /dev/null || true; }
clean() {
  unload
  rm -f "$job"
  rm -rf "/Library/Application Support/locket-probe"
}
trap clean EXIT

mkdir -m 0700 "$at"
for one in old new; do mkdir "$at/$one"; echo "$RANDOM" > "$at/$one/name"; done
old=$(nix-store --add "$at/old")
new=$(nix-store --add "$at/new")
ln -s "$old" "$at/current"

# How an activation goes: `fails`, or `hangs`, for the new system alone.
cat > "$at/activate" <<ACTIVATE
#!/bin/bash
echo begins >> "$at/done"
sleep 3
if [ "\$1" = "$new" ] && [ -e "$at/hangs" ]; then sleep 1000; fi
ln -sfn "\$1" "$at/current"
if [ "\$1" = "$new" ] && [ -e "$at/fails" ]; then echo "a job does not start"; exit 1; fi
echo ends >> "$at/done"
ACTIVATE
cat > "$at/run" <<RUN
#!/bin/bash
exec "$trial" --folder "$at" --log "$at/log" --limit 40 --current "$at/current" --profile "$at/current" \\
  --idle /usr/bin/true --activate "$at/activate" --keep /usr/bin/true --restart /usr/bin/false
RUN
chmod +x "$at/activate" "$at/run"
cat > "$job" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>Label</key><string>$label</string>
<key>ProgramArguments</key><array><string>$launcher</string><string>$at/run</string></array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>StandardErrorPath</key><string>$at/errors</string>
</dict></plist>
PLIST

serial=0
fail() {
  echo "NOT SHOWN: $*" >&2
  tail "$at/switch" "$at/log" "$at/errors" >&2 || true
  exit 1
}
# Waits at most $1 seconds until the switch is at the stage $2.
until_at() {
  local waited
  for ((waited = 0; waited < $1; waited++)); do
    if grep -q "\"serial\":$serial,.*\"stage\":.*$2" "$at/switch" 2> /dev/null; then return; fi
    sleep 1
  done
  fail "the switch is not at $2 after $1 s"
}
# Asks for the new system, and starts the program as the controller does.
ask() {
  serial=$((serial + 1))
  echo "{\"serial\":$serial,\"system\":\"$new\",\"restarts\":false}" > "$at/asked"
  launchctl kickstart system/$label
}
back() {
  until_at "$1" '"ended":"'
  [ "$(readlink "$at/current")" = "$old" ] || fail "it does not run the old system"
  if pgrep -f "sleep 1000" > /dev/null; then fail "the activation still runs"; fi
  grep -qF "$2" "$at/switch" || fail "it does not say \"$2\""
  echo "SHOWN: $3"
}

launchctl bootstrap system "$job"
sleep 2
if launchctl print system/$label | grep -q 'pid = '; then fail "it ends where nothing is asked for"; fi
echo "SHOWN: it ends where nothing is asked for"

ask
back 70 "not confirmed before the timeout" "it goes back once the time is over"

touch "$at/fails"
ask
back 30 "a job does not start" "it goes back from a system whose activation fails, and says why"
rm "$at/fails"

touch "$at/hangs"
ask
back 70 "did not end" "it ends an activation that hangs, and goes back"
rm "$at/hangs"

rm "$at/done"
ask
until_at 20 '"activating"'
pkill -KILL -f "$trial --folder $at"
back 40 "host restarted while it switched" "it goes back once it was killed as it activated"
[ "$(uniq "$at/done" | wc -l)" -eq 4 ] || fail "it goes back while the activation still runs"

ask
until_at 20 '"waiting"'
pkill -KILL -f "$trial --folder $at"
back 40 "host restarted while it switched" "launchd starts it again once it was killed, and it goes back"

ask
until_at 20 '"waiting"'
# A new file of the job does not end it, as an activation that changes it writes one.
sed 's/<true\/>/<true\/><!-- another -->/' "$job" > "$job.new"
mv "$job.new" "$job"
sleep 2
launchctl print system/$label | grep -q 'pid = ' || fail "it goes on while its file changes"
unload
sleep 2
launchctl bootstrap system "$job"
back 40 "host restarted while it switched" "it goes back as the Mac starts again"

ask
until_at 20 '"waiting"'
echo "\"$new\"" > "$at/answered"
until_at 20 '"ended":null'
[ "$(readlink "$at/current")" = "$new" ] || fail "it does not run the new system"
[ "$(cat "$at/kept")" = "$new" ] || fail "it does not say that it keeps the new system"
echo "SHOWN: it keeps a system that is answered"
echo "SHOWN: all"
