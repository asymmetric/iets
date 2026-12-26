# Trace messages and the first error must come in one-worker order.
let slow = n: if n == 0 then 0 else slow (n - 1);
in builtins.genList (i: builtins.seq (slow (2000 - 30 * i)) (builtins.trace "item ${toString i}" (if i == 50 then throw "item 50" else i))) 64
