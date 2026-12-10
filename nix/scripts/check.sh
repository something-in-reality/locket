#!/usr/bin/env bash
# The tree's one type check, the dev shell's `locket-check` and `nix/check`. Nothing else runs
# cargo while code is being written.
#
#   nix/check run         Checks the tree whenever a source changes, for as long as it runs: the
#                          workspace for this machine, then every component and example for
#                          wasm32-wasip3.
#                          Each round replaces target/check/log.
#   nix/check [<path>...]  Waits for a round that checked the sources as they are now, then prints
#                          its diagnostics under the paths, or all of them. Exits 1 if it printed
#                          any error.
set -euo pipefail
top=$(git rev-parse --show-toplevel)
cd "$top"
out=target/check
mkdir -p "$out"

# Prints a line that changes when a source does.
sources() {
  fd --type f -e rs -e toml -e wit -e lock --exclude target --exclude proofs . \
    --exec-batch stat --format '%Y %n' | sort | sha256sum
}

# Prints the version-qualified name of each component's and example's package: `log@<version>` is
# the workspace's `log`, where `log` alone is also a crate of the registry.
components() {
  local version manifest
  version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
  for manifest in components/*/Cargo.toml examples/*/Cargo.toml; do
    [ -e "$manifest" ] && printf -- '-p %s@%s ' "$(basename "$(dirname "$manifest")")" "$version"
  done
}

if [ "${1-}" = run ]; then
  seen=
  round=0
  while :; do
    now=$(sources)
    if [ "$now" = "$seen" ]; then
      sleep 5
      continue
    fi
    # A batch is still being written: check what the tree holds once it has been quiet a moment.
    sleep 10
    seen=$(sources)
    round=$((round + 1))
    started=$(date +%s)
    {
      echo "== native"
      nix/cg check --workspace --all-targets --keep-going --color never 2>&1 || true
      echo
      echo "== wasm32-wasip3"
      # shellcheck disable=SC2046
      nix/cg check --target wasm32-wasip3 --keep-going --color never $(components) 2>&1 || true
    } >"$out/log.tmp"
    {
      echo "# round $round started $started finished $(date +%s)"
      cat "$out/log.tmp"
    } >"$out/log.new"
    mv "$out/log.new" "$out/log"
    echo "$seen" >"$out/checked"
  done
fi

until [ -e "$out/checked" ] && [ "$(cat "$out/checked")" = "$(sources)" ]; do
  sleep 3
done
head -n 1 "$out/log"
pattern=$(printf '%s|' "${@:-.}")
# A diagnostic is a paragraph; one is printed when it points into a path.
sed -E 's/^(error|warning)/\n\1/' "$out/log" |
  awk -v RS= -v ORS='\n\n' -v paths="(${pattern%|})" '
    $0 ~ ("--> (\\./)?" paths) || (paths == "(.)" && /^(error|warning)/)
  ' | tee "$out/last"
! grep -q '^error' "$out/last"
