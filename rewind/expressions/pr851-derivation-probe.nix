# PR 851: a helper's derivation must stay hidden until it is demanded.
let
  d = i: derivation { name = "probe-${toString i}"; system = "x86_64-linux"; builder = "/bin/sh"; };
  path = i: builtins.unsafeDiscardStringContext (d i).drvPath;
in
builtins.genList (i: if i < 32 then builtins.pathExists (path (i + 32)) else (d i).drvPath) 64
