# PR 463: a failure seen first by a helper must keep the first caller's trace.
let
  slow = n: if n == 0 then 0 else slow (n - 1);
  x = throw "shared";
  tries = builtins.genList (i:
    if i == 0 then builtins.seq (slow 5000) (builtins.tryEval (builtins.addErrorContext "first" x))
    else builtins.tryEval (builtins.addErrorContext "later" x)) 64;
in
builtins.deepSeq tries (builtins.addErrorContext "last" x)
