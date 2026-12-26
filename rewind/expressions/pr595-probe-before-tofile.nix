# PR 595: a helper that writes a file early must not change an earlier probe.
let target = builtins.storeDir + "/cf0wf52a31rimnr9ijggkhv72jnnkipl-rewind-probe"; in
builtins.genList (i:
  if i == 48 then builtins.toFile "rewind-probe" "contents"
  else builtins.pathExists target) 64
