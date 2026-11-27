#!/usr/bin/env bash
# usage: tools/sweep.sh <g2g checkout> <runs dir>
set -euo pipefail

main() {
  local g2g=$1 runs=$2
  local calliope
  calliope=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
  mkdir -p "$runs"
  exec 9>"$runs/lock"
  flock --nonblock 9 || { echo "another sweep holds $runs/lock" >&2; exit 1; }

  local checkout
  for checkout in "$calliope" "$g2g"; do
    [ -z "$(git -C "$checkout" status --porcelain)" ] || { echo "$checkout has local changes" >&2; exit 1; }
    git -C "$checkout" fetch --quiet origin master
    git -C "$checkout" checkout --quiet --detach FETCH_HEAD
  done

  CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$runs/target-calliope" \
    cargo build --release --locked -q --manifest-path "$calliope/Cargo.toml" -p calliope-cli
  CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$runs/target-g2g" \
    cargo build --release --locked -q --manifest-path "$g2g/Cargo.toml" -p g2g-plugins --bin g2g-launch \
    --features linux-full,tooling-json
  export CALLIOPE_G2G_LAUNCH="$runs/target-g2g/release/g2g-launch"

  local previous run
  previous=$(find "$runs" -mindepth 2 -maxdepth 2 -name revisions -printf '%h\n' | sort | tail -n 1)
  run="$runs/$(date +%Y%m%d-%H%M%S)"
  mkdir "$run"
  trap "rm -rf '$run'/work-*" EXIT
  local calliope_binary="$runs/target-calliope/release/calliope"
  cd "$calliope"
  local tree
  for tree in fate-suite gst-medias; do
    echo "decode $tree $(date -Is)"
    "$calliope_binary" sweep --jobs 40 --title "$tree" --corpus "corpus/$tree.toml" \
      --workdir "$run/work-$tree" --report "$run/$tree.json" >/dev/null
    rm -rf "$run/work-$tree"
    echo "seek $tree $(date -Is)"
    "$calliope_binary" sweep --jobs 40 --mode seek --agreeing "$run/$tree.json" --title "$tree seek" \
      --corpus "corpus/$tree.toml" --workdir "$run/work-$tree-seek" --report "$run/$tree-seek.json" >/dev/null
    rm -rf "$run/work-$tree-seek"
  done
  printf 'g2g %s\ncalliope %s\n' "$(git -C "$g2g" rev-parse --short HEAD)" "$(git -C "$calliope" rev-parse --short HEAD)" \
    >"$run/revisions"
  echo "end $(date -Is)"

  if [ -z "$previous" ]; then
    echo "no previous run in $runs to compare with"
    exit 0
  fi
  python3 -I "$calliope/tools/sweep-diff.py" "$previous" "$run"
}

# bash reads a script as it runs, and the checkout step rewrites this file
main "$@"
exit
