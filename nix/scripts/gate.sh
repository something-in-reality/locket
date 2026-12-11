#!/usr/bin/env bash
# The whole build and every test, the dev shell's `locket-gate` and `nix/gate`, run at the end of
# a batch, cheapest step first. A step that fails ends the gate, having reported every failure of
# its own.
#
#   nix/gate [--from <step> | --only <step>] [<nextest argument>...]
#
#   fmt     Formats the Rust and the nix in place with `nix fmt`, and names each file it changed.
#   tree    Each crate's dependencies on the tree against nix/tree.toml (tests/tests/tree.rs).
#   nix     `nix flake check`: the flake's checks on this machine's system (nix/checks.nix), the
#           rules of the modules and what a host installs, the package, the base image and the
#           app `locket new app` writes. Skipped where no file the flake reads has changed since
#           the last gate that passed.
#   wasm    The components and the examples for wasm32-wasip3 as a release builds them, into
#           target/wasm32-wasip3/release where the tests load them from, and each component laid
#           out as a release holds it (nix/scripts/component.sh) in target/components/<name>/,
#           where a `locket` built in the dev shell reads them; then the guests the runtime's, the
#           log's and the blob store's tests run.
#   clippy  Clippy with warnings denied, on the `locket` binary as it is released and on the
#           workspace.
#   test    The workspace's tests, with the arguments given to `cargo nextest run`.
#
# `--from <step>` begins at that step, where the earlier ones passed on the tree as it is, and
# `--only <step>` runs that step alone. Each
# step prints one line, its name, whether it passed, and its seconds, and writes its output to
# target/gate/<step>.log. Exits 1 where a step failed.
set -uo pipefail
top=$(git rev-parse --show-toplevel)
cd "$top"
out=target/gate
mkdir -p "$out"

steps=(fmt tree nix wasm clippy test)
from=fmt
if [ "${1-}" = --from ] || [ "${1-}" = --only ]; then
  from=${2-}
  case " ${steps[*]} " in
    *" $from "*) ;;
    *)
      echo "usage: nix/gate [--from <step> | --only <step>] [<nextest argument>...], a step being one of: ${steps[*]}" >&2
      exit 2
      ;;
  esac
  [ "$1" = --only ] && steps=("$from")
  shift 2
fi

# Prints a line for each formatted source, its hash and its name.
formatted() {
  git ls-files -z -- '*.rs' '*.nix' | xargs -0 sha256sum 2>/dev/null
}

# Prints a line that changes when a file the flake's checks read does: any file of the tree but
# the proofs and the prose.
evaluated() {
  {
    git ls-files -z -- . ':!:proofs' ':!:*.md'
    git ls-files -z --others --exclude-standard -- . ':!:proofs' ':!:*.md'
  } | xargs -0 sha256sum 2>/dev/null | sha256sum
}

step_fmt() {
  local before
  before=$(formatted)
  nix fmt || return
  diff <(echo "$before") <(formatted) | sed -n 's/^> [0-9a-f]*  /formatted /p' >&3 || true
}

step_tree() {
  nix/cg test -p locket-test --test tree --locked
}

step_nix() {
  local tree
  tree=$(evaluated)
  if [ "$tree" = "$(cat "$out/nix.passed" 2>/dev/null)" ]; then
    echo "unchanged since the last check that passed"
    return
  fi
  nix flake check "$top" || return
  echo "$tree" >"$out/nix.passed"
}

step_wasm() {
  local crate guests
  # shellcheck disable=SC2046
  nix/cg build --release --target wasm32-wasip3 --locked \
    $(bash nix/scripts/component.sh packages components/* examples/*) || return
  for crate in components/*; do
    bash nix/scripts/component.sh layout target/wasm32-wasip3/release "${crate#components/}" \
      "$crate" "target/components/${crate#components/}" || return
  done
  for guests in */guests; do
    "$guests/build" --locked || return
  done
}

step_clippy() {
  local failed=0
  nix/cg clippy -p locket-cli --locked --keep-going -- --deny warnings || failed=1
  nix/cg clippy --workspace --all-targets --locked --keep-going -- --deny warnings || failed=1
  return "$failed"
}

step_test() {
  nix/cg nextest run --workspace --locked --no-fail-fast "$@"
}

begun=
for step in "${steps[@]}"; do
  [ "$step" = "$from" ] && begun=1
  [ -n "$begun" ] || continue
  started=$(date +%s)
  if [ "$step" = test ]; then
    "step_$step" "$@" 3>&1 >"$out/$step.log" 2>&1
  else
    "step_$step" 3>&1 >"$out/$step.log" 2>&1
  fi
  status=$?
  seconds=$(($(date +%s) - started))
  if [ "$status" -ne 0 ]; then
    echo "$step failed ${seconds}s: $out/$step.log"
    exit 1
  fi
  echo "$step passed ${seconds}s"
done
