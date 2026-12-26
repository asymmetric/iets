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
check() {
  local t=$1 log=$out/$1-$v.txt start=$SECONDS differ code
  "$rewind" check --root "$root" --cores 4 --mem 2560 --epoch 1790985600 \
    --timeout 300 --schedules "$schedules" --all --no-narrow -- "$job/bin/job" "$t" \
    > "$log" 2>&1 || true
  if ! grep -q '^schedule *0:' "$log"; then
    failed=1; echo "FAILED $t: rewind check did not run"; tail -n 5 "$log"; return
  fi
  differ=$(grep -cE '^schedule +[0-9]+: +(exited:[^0]|[^e])' "$log" || true)
  codes=$(grep -E '^schedule' "$log" | awk '{print $3}' | sort | uniq -c | tr -s ' \n' ' ')
  echo "RESULT $t $v differ=$differ of $((schedules + 1)) in $((SECONDS - start)) s:$codes"
  [ "$differ" -gt 0 ] || return 0
  # one failing run of each kind: what differed, and whether it replays
  for code in $(grep -E '^schedule' "$log" | awk '$3 != "exited:0" {print $3}' | sort -u); do
    run=$(grep -E '^schedule' "$log" | awk -v c="$code" '$3 == c {print $NF; exit}')
    { echo "--- $code, run $run"; "$rewind" log "$run"; "$rewind" replay "$run"; } 2>&1 | head -n 40 | cut -c1-600 | tee -a "$log" || true
  done
}
n=0
shard=${SHARD:-0}
shards=${SHARDS:-1}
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

  for size in small large; do
    job=$(nix build --impure --no-link --print-out-paths --file "$here/job.nix" "$size" \
      --argstr nixpkgs "$nixpkgs" --argstr iets "$iets" --argstr tests "$tree/tests" --argstr expressions "$here/expressions")
    root=$work/root-$size-$v
    [ ! -e "$root" ] || { chmod -R u+w "$root"; rm -rf "$root"; }
    mkdir -p "$root"/{nix/store,tmp,etc,dev,proc,sys}
    nix-store -qR "$job" | xargs cp -a -t "$root/nix/store"
    if [ "$size" = large ]; then
      tests=$(grep -l '<nixpkgs>' "$here"/expressions/*.nix)
    else
      tests=$(grep -L '<nixpkgs>' "$here"/expressions/*.nix; cat "$here/lang-tests.txt")
    fi
    for t in $tests; do
      n=$((n + 1))
      [ $((n % shards)) -eq "$shard" ] || continue
      check "$(basename "$t" .nix)"
    done
  done
done
exit "$failed"
