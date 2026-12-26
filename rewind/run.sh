#!/usr/bin/env bash
# Runs iets under rewindvm. Needs x86_64 Linux, /dev/kvm and Nix.
# usage: run.sh IETS_CHECKOUT [SCHEDULES] [plain|points]...
# Results land in ./rewind-results.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
src=$(cd "$1" && pwd)
schedules=${2:-64}
variants=("${@:3}")
[ ${#variants[@]} -gt 0 ] || variants=(plain points)
rev=51ce09e8
work=${WORK:-$HOME/.cache/iets-rewind}
binaries=$work/binaries
out=$PWD/rewind-results
mkdir -p "$work" "$out"
nix() { command nix --extra-experimental-features 'nix-command flakes' "$@"; }

rewind=$work/rewind-x86_64-linux/bin/rewind
[ -x "$rewind" ] || curl -fsSL https://github.com/fzakaria/rewindvm/releases/download/v0.20.0/rewind-x86_64-linux.tar.gz | tar xz -C "$work"
"$rewind" doctor | tee "$out/doctor.txt" || true

failed=0
for v in "${variants[@]}"; do
  tree=$work/$v
  rm -rf "$tree"; mkdir "$tree"
  git -C "$src" archive "$rev" | tar x -C "$tree"
  [ "$v" = plain ] || patch -d "$tree" -p1 < "$here/schedule-points.patch"
  nixpkgs=$(nix eval --raw --impure --expr "(builtins.getFlake \"path:$tree\").inputs.nixpkgs.outPath")

  iets=$(nix eval --raw "path:$tree#default.outPath")
  nix copy --no-check-sigs --from "file://$binaries" "$iets" 2>/dev/null || {
    nix build "path:$tree#default" --no-link
    nix copy --to "file://$binaries" "$iets"
  }

  for t in function-equality deadlock hello; do
    job=$(nix build --impure --no-link --print-out-paths --file "$here/job.nix" \
      --argstr nixpkgs "$nixpkgs" --argstr iets "$iets" --argstr name "$t" --argstr expr "$here/$t.nix")
    root=$work/root-$t-$v
    [ ! -e "$root" ] || { chmod -R u+w "$root"; rm -rf "$root"; }
    mkdir -p "$root"/{nix/store,tmp,etc,dev,proc,sys}
    nix-store -qR "$job" | xargs cp -a -t "$root/nix/store"

    log=$out/$t-$v.txt
    echo "== $t, $v binary"
    start=$SECONDS
    "$rewind" check --root "$root" --cores 4 --mem 2048 --epoch 1790985600 \
      --timeout 300 --schedules "$schedules" --all --no-narrow -- "$job/bin/job" \
      > "$log" 2>&1 || true
    echo "$((SECONDS - start)) s" | tee -a "$log"
    grep -q '^schedule *0:' "$log" || { failed=1; echo "FAILED: rewind check did not run"; cat "$log"; continue; }
    # the newest run is one of the schedules just tried
    "$rewind" replay @ 2>&1 | tee -a "$log" || true
    "$rewind" log @ 2>&1 | tail -n 15 >> "$log" || true
  done
done
exit "$failed"
