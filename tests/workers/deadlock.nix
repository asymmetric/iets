# Workers that wait for each other, so the scheduler has to break the cycle.
let
  n = 64;
  mod = a: a - (a / n) * n;
  spin = k: if k == 0 then 0 else spin (k - 1);
  xs = builtins.genList (i: { v = spin (200 + 37 * mod (i * 7)) + (builtins.elemAt xs (mod (i + 1))).v; }) n;
in xs
