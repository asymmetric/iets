# The guest's side: evaluate one expression at one worker, then at four, and
# fail when they differ. Exit 1: result or exit code. Exit 3: only stderr.
{ nixpkgs, iets, tests, expressions }:
let
  source = builtins.storePath nixpkgs;
  pkgs = import source { system = "x86_64-linux"; };
  lang = builtins.path { path = tests; name = "iets-tests"; };
  own = builtins.path { path = expressions; name = "rewind-expressions"; };
in
{
  small = pkgs.writeShellScriptBin "job" ''
    export PATH=${pkgs.coreutils}/bin:${pkgs.diffutils}/bin HOME=/tmp/home TEST_VAR=foo
    mkdir -p /tmp/home
    if [ -e ${own}/$1.nix ]; then
      cd ${own}; file=$1.nix
    else
      cd ${lang}; file=lang/$1.nix; export NIX_PATH=lang/dir3:lang/dir4
      [ ! -e lang/$1.flags ] || read -r flags < lang/$1.flags || true
    fi
    for w in 1 4; do
      IETS_WORKERS=$w ${builtins.storePath iets}/bin/iets eval --no-cache --impure --strict $flags $IETS_ARGS $file > /tmp/$w.out 2> /tmp/$w.err
      echo "exit $?" >> /tmp/$w.out
    done
    diff /tmp/1.out /tmp/4.out | head -c 4000
    [ ''${PIPESTATUS[0]} -eq 0 ] || exit 1
    diff /tmp/1.err /tmp/4.err | head -c 4000
    [ ''${PIPESTATUS[0]} -eq 0 ] || exit 3
  '';
  # for the expressions that need Nixpkgs, whose source is most of the image
  large = pkgs.writeShellScriptBin "job" ''
    export IETS_ARGS="-I nixpkgs=${source}"
    exec ${(import ./job.nix { inherit nixpkgs iets tests expressions; }).small}/bin/job "$@"
  '';
}
