# One rewind job: evaluate `expr` at four workers and fail when the output
# differs from what one worker prints.
{ nixpkgs, iets, name, expr }:
let
  source = builtins.storePath nixpkgs;
  pkgs = import nixpkgs { system = "x86_64-linux"; };
  bin = "${builtins.storePath iets}/bin/iets";
  file = "${builtins.path { path = expr; name = "${name}.nix"; }}";
  flags = "eval --no-cache --strict --impure -I nixpkgs=${source} ${file}";
  expected = pkgs.runCommand "${name}-one-worker" { } ''
    export HOME=$TMPDIR
    IETS_WORKERS=1 ${bin} ${flags} > $out 2>&1 || true
  '';
in
pkgs.writeShellScriptBin "job" ''
  export PATH=${pkgs.coreutils}/bin:${pkgs.diffutils}/bin HOME=/tmp IETS_WORKERS=4
  mkdir -p /tmp
  ${bin} ${flags} > /tmp/out 2>&1
  echo "iets exit $?"
  diff ${expected} /tmp/out
''
