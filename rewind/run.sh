#!/usr/bin/env bash
# Runs iets under rewindvm. Needs x86_64 Linux, /dev/kvm and Nix.
# usage: run.sh IETS_CHECKOUT [SCHEDULES]     results land in ./rewind-results
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
src=$(cd "$1" && pwd)
schedules=${2:-64}
rev=51ce09e8
work=${WORK:-$HOME/.cache/iets-rewind}
out=$PWD/rewind-results
mkdir -p "$work" "$out"
nix() { command nix --extra-experimental-features 'nix-command flakes' "$@"; }

[ -r /dev/kvm ] && [ -w /dev/kvm ] || { echo "no usable /dev/kvm on this machine" >&2; exit 2; }

rewind=$work/rewind-x86_64-linux/bin/rewind
[ -x "$rewind" ] || curl -fsSL https://github.com/fzakaria/rewindvm/releases/download/v0.20.0/rewind-x86_64-linux.tar.gz | tar xz -C "$work"
"$rewind" doctor | tee "$out/doctor.txt" || true
"$rewind" pmu status | tee "$out/pmu.txt" || true

for v in plain points; do
  rm -rf "$work/$v"; mkdir "$work/$v"
  git -C "$src" archive "$rev" | tar x -C "$work/$v"
done
patch -d "$work/points" -p1 < "$here/schedule-points.patch"
nixpkgs=$(nix eval --raw --impure --expr "(builtins.getFlake \"path:$work/plain\").inputs.nixpkgs.outPath")

for v in plain points; do
  iets=$(nix build "path:$work/$v#default" --no-link --print-out-paths)
  for t in function-equality deadlock hello; do
    job=$(nix build --impure --no-link --print-out-paths --file "$here/job.nix" \
      --argstr nixpkgs "$nixpkgs" --argstr iets "$iets" --argstr name "$t" --argstr expr "$here/$t.nix")
    echo "== $t, $v binary"
    start=$SECONDS
    "$rewind" check --store-path "$job" --cores 4 --mem 2048 --epoch 1790985600 \
      --timeout 300 --schedules "$schedules" --all --no-narrow -- job \
      > "$out/$t-$v.txt" 2>&1 || true
    echo "$((SECONDS - start)) s" >> "$out/$t-$v.txt"
    # the newest run is one of the schedules just tried
    "$rewind" replay @ >> "$out/$t-$v.txt" 2>&1 || true
    tail -n 4 "$out/$t-$v.txt"
  done
done
