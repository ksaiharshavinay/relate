### Fixed

- A statement whose only clause is a read-only `CALL { … }` subquery is
  no longer classified as a write. The planner's access fold now
  classifies a `CALL { … }` by its body's branches — a write in any
  branch (a UNION arm, a NEXT stage, a nested `CALL { … }`) still makes
  the statement a write, and a body that only reads leaves it a read —
  so `EXPLAIN`, Bolt, HTTP and the Python and C clients now report `r`
  for a read-only subquery statement instead of `w` / `rw`. Surfaces
  that admit only reads follow the corrected classification: the MCP
  read tool and HTTP READ transactions now accept such statements.
  Read-only enforcement is unchanged: it keys on the executor's
  mutation fact, never the classification, and `CALL { … } IN
  TRANSACTIONS` still takes the write route, whose batches commit
  whether or not the body writes.
