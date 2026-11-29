### Fixed

- A quantified path pattern whose inner `WHERE` reads a singleton declared
  later in the pattern (`(a)-[e]->(b) WHERE a.h > u.h` before `(u)`) no
  longer drops trails that are valid once that singleton is bound: the
  predicate is evaluated per iteration against the final binding.
