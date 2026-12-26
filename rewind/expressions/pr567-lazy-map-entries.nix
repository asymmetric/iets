# PR 567: a mapped entry nobody demanded must still print as unevaluated.
let
  s = { a = builtins.length [ 0 0 ]; b = builtins.length [ 0 ]; };
  m = builtins.mapAttrs (_: v: v) s;
  wide = builtins.genList (i: builtins.mapAttrs (_: v: v + i) s) 32;
in
builtins.trace (builtins.deepSeq (map (x: x.a) wide) wide) (builtins.trace m (builtins.trace s (m.a + 2)))
