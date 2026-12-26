# PR 607, repeated so that helpers take part: which field equality compares
# first depends on which attribute name was created first.
let
  check = n: f:
    let
      earlier = toString n;
      later = toString (n + 1);
      fields = a: b: builtins.listToAttrs [
        { name = earlier; value = a; }
        { name = later; value = b; }
      ];
      compare = x: fields x (throw "compared the wrong field");
    in builtins.seq (f later (fields 0 0)) (builtins.tryEval (compare 0 == compare 1)).success;
  fs = [ builtins.getAttr builtins.hasAttr (name: set: builtins.catAttrs name (builtins.seq set [ set ])) ];
in
builtins.genList (i: map (f: check (97532600 + 6 * i) f) fs) 48
