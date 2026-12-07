//! The one read/write/schema fold over a statement's clauses, shared by
//! the ADR-0116 §4 namespace write gate ([`crate::namespaces::is_write`])
//! and the Neo4j Query API v2 `queryType` classifier
//! ([`crate::query_type::query_type`]): both are projections of
//! [`plan_access`], so their traversal coverage and clause classification
//! cannot drift apart.
//!
//! Coverage: each part's TOP-LEVEL clauses (UNION arms are parts; NEXT
//! stages recurse via [`crate::walk_plan_parts`] on plans and
//! [`crate::walk_query_parts`] on nested branch queries), with
//! `WHEN`/`ELSE` branch bodies and `CALL { … }` bodies recursed into via
//! [`query_access`] — a `CALL { … }` counts as exactly what its body's
//! branches do, so a read-only subquery is a read and a write in any of
//! its branches makes the clause a write. Deliberately NOT expression
//! subqueries: a `CALL { … }` nested in an `EXISTS`/`COUNT`/`COLLECT`
//! expression is part of its host clause, never a clause of this fold,
//! so it cannot reclassify the statement.
//!
//! Distinct from the plan-time `clause_is_write` in `validate.rs`, which
//! rejects writes inside subquery EXPRESSIONS and so inspects `CALL { … }`
//! bodies instead of classifying them outright.
//!
//! The schema-vs-write clause split lives in
//! [`crate::clause_kind::clause_class`]; this module only folds its
//! classes into [`Access`] flags.

use relate_ir::{Clause, Query};

use relate_ir::conditional_arm_queries;

use crate::clause_kind::{clause_class, procedure_call_writes, ClauseClass};
use crate::LogicalPlan;

/// The read/write/schema flags the statement fold accumulates.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Access {
    /// Any read clause (MATCH / OPTIONAL MATCH, RETURN, WITH, UNWIND, SHOW,
    /// a `CALL` of a procedure not flagged writes, USE, FINISH, …).
    pub read: bool,
    /// Any write clause (CREATE / MERGE / DELETE / SET / REMOVE / FOREACH /
    /// LOAD CSV, database / graph-type DDL, a `CALL { … }` whose body
    /// writes, a `CALL` of a writes-flagged procedure, …).
    pub write: bool,
    /// Any schema clause (CREATE/DROP INDEX, CREATE/DROP CONSTRAINT, in
    /// either IR or `Catalog` form).
    pub schema: bool,
}

impl Access {
    const READ: Access = Access {
        read: true,
        write: false,
        schema: false,
    };
    const WRITE: Access = Access {
        read: false,
        write: true,
        schema: false,
    };
    const SCHEMA: Access = Access {
        read: false,
        write: false,
        schema: true,
    };

    fn absorb(&mut self, other: Access) {
        self.read |= other.read;
        self.write |= other.write;
        self.schema |= other.schema;
    }

    /// The write projection the ADR-0116 §4 namespace gates use: schema
    /// (index/constraint DDL) mutates the catalog, so it counts as a
    /// write there.
    pub(crate) fn is_write(self) -> bool {
        self.write || self.schema
    }
}

/// Fold a whole plan: each part's top-level clauses, recursing into NEXT
/// stages.
pub(crate) fn plan_access(
    plan: &LogicalPlan,
    is_write_procedure: &mut impl FnMut(&str) -> bool,
) -> Access {
    let mut acc = Access::default();
    crate::walk_plan_parts(plan, &mut |part| {
        for clause in part {
            acc.absorb(clause_access(clause, is_write_procedure));
        }
    });
    acc
}

/// Fold a nested query — a `WHEN`/`ELSE` branch query or a `CALL { … }`
/// subquery body: its parts and its own NEXT tail, via the shared
/// [`crate::walk_query_parts`].
fn query_access(query: &Query, is_write_procedure: &mut impl FnMut(&str) -> bool) -> Access {
    let mut acc = Access::default();
    crate::walk_query_parts(query, &mut |part| {
        for clause in part {
            acc.absorb(clause_access(clause, is_write_procedure));
        }
    });
    acc
}

/// Classify one top-level clause into the fold. A `CALL` yields both bits
/// from one predicate call; [`crate::query_type::query_type`] still ORs in
/// [`crate::namespaces::plan_calls_write_procedure`]'s full-tree sweep for
/// the positions this fold skips (expression subqueries and the `CALL`s
/// nested inside them).
fn clause_access(clause: &Clause, is_write_procedure: &mut impl FnMut(&str) -> bool) -> Access {
    match clause {
        Clause::Call { name, .. } => {
            let write = procedure_call_writes(name, is_write_procedure);
            Access {
                read: !write,
                write,
                ..Access::default()
            }
        }
        // The body is folded like a `WHEN`/`ELSE` branch body: the clause
        // counts as exactly what its branches do — a write in any branch
        // (a UNION arm, a NEXT stage, a nested `CALL { … }`) sets the
        // write flag, and a body that only reads leaves the clause a
        // read. Read-only enforcement does not read this fold: the READ
        // access-mode gate keys on the executor's full-descent mutation
        // fact (ADR-0402 Decision 2), which already admits a read-only
        // body and refuses a writing one, so aggregating the body here
        // changes only the reported classification and the projections
        // built on it, never what a read-only connection admits.
        Clause::CallSubquery { query, .. } => query_access(query, is_write_procedure),
        Clause::Conditional {
            branches,
            else_query,
        } => {
            let mut acc = Access::default();
            for query in conditional_arm_queries(branches, else_query.as_deref()) {
                acc.absorb(query_access(query, is_write_procedure));
            }
            acc
        }
        other => match clause_class(other) {
            ClauseClass::Read => Access::READ,
            ClauseClass::Write => Access::WRITE,
            ClauseClass::Schema => Access::SCHEMA,
        },
    }
}
