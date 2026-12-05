#!/usr/bin/env bash
# Renders cached emails with the renderer at BASE (default: main) and with
# the working tree, and reports which ones look different. Before/after
# PNGs of those go to target/render-diff/png/{base,head}/<id>.png.
#
#   just render-diff [base]      LIMIT=150 WIDTH=700 by default
set -euo pipefail
# sort and join must agree on the order of the ids, whatever the locale.
export LC_ALL=C

base=${1:-main}
limit=${LIMIT:-150}
width=${WIDTH:-700}
root=$(git rev-parse --show-toplevel)
out=$root/target/render-diff
src=$out/base-src
harness=crates/mail-render/examples/render_cached.rs

cleanup() { git -C "$root" worktree remove --force "$src" 2>/dev/null || true; }
trap cleanup EXIT
cleanup
rm -rf "$out/png"
mkdir -p "$out"

git -C "$root" worktree add --quiet --detach "$src" "$base"
# The same harness on both sides; it uses only the renderer's public API.
cp "$root/$harness" "$src/$harness"

# Each tree builds into its own directory: cargo names a workspace crate
# by its path inside the workspace, the same in both, so in a shared one
# it would take one tree's build for the other's.
render() { # tree, build directory, then extra environment
    local tree=$1 target=$2
    shift 2
    (cd "$tree" && env CARGO_TARGET_DIR="$target" LIMIT="$limit" WIDTH="$width" "$@" \
        cargo run --quiet --release -p mail-render --example render_cached)
}
# "id size sum" per rendered email.
sums() { sed -nE 's/.* id= *([0-9]+) ([0-9]+x[0-9]+) .*sum=([0-9a-f]+).*/\1 \2 \3/p'; }

echo "rendering $limit cached emails at $width px with $base..."
render "$src" "$out/target" > "$out/base.txt"
echo "rendering them with the working tree..."
render "$root" "$root/target" > "$out/head.txt"

sums < "$out/base.txt" | sort > "$out/base.sums"
sums < "$out/head.txt" | sort > "$out/head.sums"
changed=$(join "$out/base.sums" "$out/head.sums" | awk '$3 != $5 { print $1 }' | sort -n | paste -sd, -)

echo "$base:    $(tail -n 1 "$out/base.txt")"
echo "working: $(tail -n 1 "$out/head.txt")"
if [ -z "$changed" ]; then
    echo "no differences"
    exit 0
fi
echo
echo "changed (id: $base -> working):"
join "$out/base.sums" "$out/head.sums" | awk '$3 != $5 { printf "  %s: %s -> %s\n", $1, $2, $4 }'
render "$src" "$out/target" ONLY_IDS="$changed" PNG_DIR="$out/png/base" > /dev/null
render "$root" "$root/target" ONLY_IDS="$changed" PNG_DIR="$out/png/head" > /dev/null
echo
echo "before/after images: $out/png/base and $out/png/head"
