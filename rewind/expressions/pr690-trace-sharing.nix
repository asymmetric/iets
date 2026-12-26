# PR 690: what builtins.trace shows of values that helpers may have forced.
let
  read = n: builtins.trace "read" "A${toString n}";
  as = builtins.genList (i: { x = read i; other = [ i (i + 1) ]; }) 16;
  bs = map (a: a // { other = false; }) as;
in
builtins.deepSeq (map (b: b.x) bs) (builtins.trace as (builtins.trace bs 17))
