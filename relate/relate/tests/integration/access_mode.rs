//! The READ access mode (ADR-0742): `Connection::set_access_mode` arms
//! the plan gate, which refuses every non-`r` statement — a write, a
//! read-write, a schema command, `EXPLAIN`-wrapped included — with the
//! AccessMode error before any work is done, while reads and the
//! writable default are untouched.

use crate::common;

use common::{connection, err_text};
use relate::{AccessMode, Connection};

/// The AccessMode refusal text of `statement` under a READ-armed
/// connection — the one spelling of the refused-run read here.
fn refused_text(conn: &mut Connection, statement: &str) -> String {
    conn.set_access_mode(AccessMode::Read);
    let err = err_text(conn.query(statement));
    conn.set_access_mode(AccessMode::Write);
    err
}

/// Every non-`r` plan class is refused with the AccessMode text naming
/// the routed database; a read runs unchanged.
#[test]
fn a_read_mode_refuses_every_non_read_statement_class() {
    let mut conn = connection();
    for statement in [
        // a write (`w`): no returned columns
        "CREATE (:Probe {k: 1})",
        // a read-write (`rw`): a write with returned columns
        "CREATE (p:Probe {k: 1}) RETURN p.k AS n",
        // a schema command (`s`)
        "CREATE CONSTRAINT probe_k FOR (n:Probe) REQUIRE n.k IS UNIQUE",
        // a data update
        "MATCH (n:NoMatch) SET n.k = 1",
        // EXPLAIN-wrapped: the gate is plan-based, like its siblings
        "EXPLAIN CREATE (:Probe {k: 1})",
    ] {
        let err = refused_text(&mut conn, statement);
        assert!(
            err.contains("Writing in read access mode not allowed. Attempted write to neo4j"),
            "{statement}: {err}"
        );
    }
    // A read runs under the mode, and the classification the refusal is
    // keyed on still reports the plan's own type beside it.
    conn.set_access_mode(AccessMode::Read);
    let explained = conn.query("EXPLAIN CREATE (p:Probe {k: 1}) RETURN p.k AS n");
    assert!(explained.is_err(), "the wrapped write is refused too");
    let result = conn.query("RETURN 1 AS n").unwrap();
    assert_eq!(result.rows.len(), 1);
    conn.set_access_mode(AccessMode::Write);
}

/// The refusal is classified through the engine's one error table: the
/// Neo4j code drivers branch on, Neo4j's access-rule GQLSTATUS, never
/// retryable.
#[test]
fn the_access_mode_refusal_is_classified_with_neo4js_codes() {
    let mut conn = connection();
    conn.set_access_mode(AccessMode::Read);
    let err = conn.query("CREATE (:Probe {k: 1})").unwrap_err();
    let info = relate_error::error_info(&err);
    assert_eq!(info.neo4j_code, relate_error::ACCESS_MODE_CODE);
    assert_eq!(info.neo4j_code, "Neo.ClientError.Statement.AccessMode");
    assert_eq!(info.gql_status, "42N02");
    assert!(!info.retryable);
    conn.set_access_mode(AccessMode::Write);
}

/// A refused statement writes nothing: the count probe after the refusal
/// reads zero.
#[test]
fn a_refused_write_writes_nothing() {
    let mut conn = connection();
    conn.set_access_mode(AccessMode::Read);
    assert!(conn.query("CREATE (:Probe {k: 1})").is_err());
    conn.set_access_mode(AccessMode::Write);
    let result = conn.query("MATCH (p:Probe) RETURN count(p) AS n").unwrap();
    assert_eq!(result.rows[0][0], relate::Value::Int(0));
}

/// The mode covers every statement of an open transaction — a read among
/// them runs — and the refusal, like any failed statement, poisons the
/// transaction for a rollback; the writable default stands after the
/// transaction ended.
#[test]
fn a_read_mode_covers_every_statement_of_a_transaction() {
    let mut conn = connection();
    conn.begin().unwrap();
    conn.set_access_mode(AccessMode::Read);
    // A read runs under the mode inside the transaction.
    let result = conn.query("RETURN 1 AS n").unwrap();
    assert_eq!(result.rows.len(), 1);
    // The refusal, like any failed statement, ends the transaction's
    // usable life; the rollback releases it.
    assert!(conn.query("CREATE (:Probe {k: 1})").is_err());
    assert!(conn.query("RETURN 1 AS n").is_err());
    conn.rollback().unwrap();
    // The mode is the caller's per-request fact, not the transaction's:
    // re-resolving it the way a surface does (a fresh request with no
    // mode) arms the writable default again.
    conn.set_access_mode(AccessMode::Write);
    conn.query("CREATE (:Probe {k: 2})").unwrap();
    let result = conn.query("MATCH (p:Probe) RETURN count(p) AS n").unwrap();
    assert_eq!(result.rows[0][0], relate::Value::Int(1));
}

/// The mode is per request, the way a statement budget is: re-arming the
/// writable default between statements is the surface's own resolution,
/// and it holds across auto-commit and explicit transactions alike.
#[test]
fn the_mode_is_re_resolved_per_request() {
    let mut conn = connection();
    // Read, then writable again, in two consecutive auto-commit requests.
    conn.set_access_mode(AccessMode::Read);
    assert!(conn.query("CREATE (:A {k: 1})").is_err());
    conn.set_access_mode(AccessMode::Write);
    conn.query("CREATE (:A {k: 1})").unwrap();
    // And back to read.
    conn.set_access_mode(AccessMode::Read);
    assert!(conn.query("CREATE (:A {k: 2})").is_err());
    let result = conn.query("MATCH (a:A) RETURN count(a) AS n").unwrap();
    assert_eq!(result.rows[0][0], relate::Value::Int(1));
}
