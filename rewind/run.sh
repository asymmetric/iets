#!/usr/bin/env bash
# Runs one expression under rewindvm, to replay a bug that depends on thread
# order. Needs x86_64 Linux, /dev/kvm and Nix. See README.md.
# usage: run.sh FILE.nix [SCHEDULES] [plain|points]    results: ./rewind-results
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
file=$(realpath --relative-to="$repo" "$1")
schedules=${2:-256}
binary=${3:-plain}
work=${WORK:-$HOME/.cache/iets-rewind}
out=$PWD/rewind-results
log=$out/check.txt
version=0.20.0
case $file in tests/*|rewind/expressions/*) ;; *) echo "put the expression in tests/ or rewind/expressions/" >&2; exit 2 ;; esac
mkdir -p "$work" "$out"
nix() { command nix --extra-experimental-features 'nix-command flakes' "$@"; }

dist=$work/rewind-$version
[ -d "$dist" ] || { mkdir "$dist.tmp"; curl -fsSL "https://github.com/fzakaria/rewindvm/releases/download/v$version/rewind-x86_64-linux.tar.gz" | tar xz -C "$dist.tmp"; mv "$dist.tmp" "$dist"; }
rewind=$dist/rewind-x86_64-linux/bin/rewind
"$rewind" doctor | tee "$out/doctor.txt" || true

tree=$work/tree
rm -rf "$tree"; mkdir "$tree"
git -C "$repo" archive HEAD | tar x -C "$tree"
[ "$binary" = plain ] || patch -d "$tree" -p1 < "$here/schedule-points.patch"
iets=$(nix build "path:$tree#default" --no-link --print-out-paths)
nixpkgs=$(nix eval --raw --impure --expr "(builtins.getFlake \"path:$tree\").inputs.nixpkgs.outPath")
size=small; ! grep -q '<nixpkgs>' "$repo/$file" || size=large
job=$(nix build --impure --no-link --print-out-paths --file "$here/job.nix" "$size" \
  --argstr nixpkgs "$nixpkgs" --argstr iets "$iets" --argstr repo "$tree")

root=$work/root
[ ! -e "$root" ] || { chmod -R u+w "$root"; rm -rf "$root"; }
mkdir -p "$root"/{nix/store,tmp,etc,dev,proc,sys}
nix-store -qR "$job" | xargs cp -a -t "$root/nix/store"

# without --all it stops at the first schedule that differs, and narrows it
"$rewind" check --root "$root" --cores 4 --mem 2560 --epoch 1790985600 \
  --timeout 300 --schedules "$schedules" -- "$job/bin/job" "$file" 2>&1 | tee "$log" || true
grep -q '^schedule *0:' "$log" || { echo "rewind check did not run" >&2; exit 2; }

for kind in passing failing; do
  run=$(sed -nE "s/^$kind: run ([0-9a-f]+).*/\1/p" "$log" | head -n 1)
  [ -n "$run" ] || { echo "no schedule differed"; exit 0; }
  "$rewind" log "$run" > "$out/$kind.log" 2>&1 || true
  "$rewind" export "$run" --replayable -o "$out/$kind.rwd"
done
"$rewind" replay "$run" | tee "$out/replay.txt"
cat "$out/failing.log"
echo "a schedule differed; the runs are in $out"
exit 1
