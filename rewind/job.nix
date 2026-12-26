# The guest's side: evaluate one file at one worker, then at four, and exit 1
# when the output, the exit code or the trace messages differ.
{ nixpkgs, iets, repo }:
let
  source = builtins.storePath nixpkgs;
  pkgs = import source { system = "x86_64-linux"; };
  tests = builtins.path { path = repo + "/tests"; name = "tests"; };
  own = builtins.path { path = repo + "/rewind/expressions"; name = "expressions"; };
  job = args: pkgs.writeShellScriptBin "job" ''
    export PATH=${pkgs.coreutils}/bin:${pkgs.diffutils}/bin:${pkgs.gnugrep}/bin
    export HOME=/tmp/home TEST_VAR=foo NIX_PATH=lang/dir3:lang/dir4
    mkdir -p /tmp/home
    case $1 in
      tests/*) cd ${tests}; file=''${1#tests/} ;;
      *) cd ${own}; file=''${1##*/} ;;
    esac
    flags=${"$"}{file%.nix}.flags
    if [ -e "$flags" ]; then read -r flags < "$flags" || true; else flags=; fi
    for w in 1 4; do
      ${builtins.storePath iets}/bin/iets eval --workers $w --no-cache --impure --strict ${args} $flags "$file" > /tmp/$w.out 2> /tmp/$w.err
      echo "exit $?" >> /tmp/$w.out
      grep -aE '^(trace|evaluation warning): ' /tmp/$w.err >> /tmp/$w.out || true
    done
    diff /tmp/1.out /tmp/4.out > /tmp/diff && exit 0
    head -c 4000 /tmp/diff
    exit 1
  '';
in
{
  small = job "";
  # for a file that needs Nixpkgs, whose source is most of the image
  large = job "-I nixpkgs=${source}";
}
