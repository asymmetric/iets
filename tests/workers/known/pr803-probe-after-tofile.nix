# PR 803: a helper's early miss on a store path must not stick.
let
  target = builtins.storeDir + "/cf0wf52a31rimnr9ijggkhv72jnnkipl-rewind-probe";
  slow = n: if n == 0 then 0 else slow (n - 1);
in
[ (builtins.seq (slow 3000) (builtins.toFile "rewind-probe" "contents")) ]
++ builtins.genList (_: builtins.pathExists target) 32
++ [ (toString (builtins.findFile [ { prefix = "x"; path = target; } { prefix = "x"; path = "/"; } ] "x")) ]
