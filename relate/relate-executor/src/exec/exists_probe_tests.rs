use std::collections::{BTreeMap, HashSet};

use relate_core::NodeId;

use crate::graph::Graph;

use super::test_support::{exec_cypher, int_cell};
use super::*;

fn person(g: &Graph, id: Option<i64>) -> NodeId {
    let mut props = BTreeMap::new();
    if let Some(id) = id {
        props.insert("id".into(), Value::Int(id));
    }
    g.create_node(vec!["Person".into()], props).unwrap()
}

fn org(g: &Graph, name: &str, kind: &str) -> NodeId {
    g.create_node(
        vec!["Org".into()],
        BTreeMap::from([
            ("name".into(), Value::String(name.into())),
            ("kind".into(), Value::String(kind.into())),
        ]),
    )
    .unwrap()
}

/// Residual `WHERE` drops hops, nulls do not enter `COUNT(DISTINCT ...)`,
/// and `ORDER BY ... LIMIT 1` keeps the winning group. The grouped result
/// matches a full scan of the same pattern.
#[test]
fn filtered_count_distinct_matches_scan_and_limit() {
    let g = Graph::default();
    g.begin_write().unwrap();
    let alpha = org(&g, "Alpha", "company");
    let beta = org(&g, "Beta", "lab");
    let gamma = org(&g, "Gamma", "company");
    let quiet = org(&g, "Quiet", "company");
    for (person_id, org_id) in [
        (Some(1), alpha),
        (Some(2), alpha),
        (Some(1), alpha),
        (None, alpha),
        (Some(9), beta),
        (Some(3), gamma),
        (None, quiet),
    ] {
        let p = person(&g, person_id);
        g.create_rel(p, org_id, "AT".into(), BTreeMap::new())
            .unwrap();
    }
    g.commit_write();

    let scanned = exec_cypher(
        &g,
        "MATCH (p:Person)-[:AT]->(o:Org) WHERE o.kind <> 'lab' \
         RETURN p.id AS id, o.name AS name",
    );
    let mut expected: BTreeMap<String, HashSet<i64>> = BTreeMap::new();
    for row in &scanned.rows {
        let name = row[1].as_string().unwrap().to_string();
        let entry = expected.entry(name).or_default();
        if let Some(id) = int_cell(&row[0]) {
            entry.insert(id);
        }
    }
    assert_eq!(
        expected.keys().cloned().collect::<Vec<_>>(),
        vec![
            "Alpha".to_string(),
            "Gamma".to_string(),
            "Quiet".to_string()
        ]
    );
    assert_eq!(expected["Alpha"].len(), 2);
    assert_eq!(expected["Gamma"].len(), 1);
    assert!(expected["Quiet"].is_empty());

    let folded = exec_cypher(
        &g,
        "MATCH (p:Person)-[:AT]->(o:Org) WHERE o.kind <> 'lab' \
         RETURN count(DISTINCT p.id) AS num, o.name AS name",
    );
    let mut got: Vec<(String, i64)> = folded
        .rows
        .iter()
        .map(|row| {
            (
                row[1].as_string().unwrap().to_string(),
                row[0].as_int().unwrap(),
            )
        })
        .collect();
    got.sort();
    let mut want: Vec<(String, i64)> = expected
        .iter()
        .map(|(name, ids)| (name.clone(), ids.len() as i64))
        .collect();
    want.sort();
    assert_eq!(got, want);

    let top = exec_cypher(
        &g,
        "MATCH (p:Person)-[:AT]->(o:Org) WHERE o.kind <> 'lab' \
         RETURN count(DISTINCT p.id) AS num, o.name AS name \
         ORDER BY num DESC LIMIT 1",
    );
    assert_eq!(top.rows.len(), 1);
    assert_eq!(top.rows[0][0], Value::Int(2));
    assert_eq!(top.rows[0][1], Value::String("Alpha".into()));
}

fn comment_reply_graph(connect: bool, comment_id: Option<i64>, decoys: i64) -> Graph {
    let g = Graph::default();
    g.begin_write().unwrap();
    let author = person(&g, Some(7));
    let other = person(&g, Some(8));
    let post = g.create_node(vec!["Post".into()], BTreeMap::new()).unwrap();
    g.create_rel(
        post,
        if connect { author } else { other },
        "BY".into(),
        BTreeMap::new(),
    )
    .unwrap();
    let mut props = BTreeMap::new();
    if let Some(id) = comment_id {
        props.insert("id".into(), Value::Int(id));
    }
    let comment = g.create_node(vec!["Comment".into()], props).unwrap();
    g.create_rel(comment, author, "CREATED".into(), BTreeMap::new())
        .unwrap();
    for _ in 0..decoys {
        let extra = g.create_node(vec!["Post".into()], BTreeMap::new()).unwrap();
        g.create_rel(extra, other, "BY".into(), BTreeMap::new())
            .unwrap();
        g.create_rel(comment, extra, "REPLY".into(), BTreeMap::new())
            .unwrap();
    }
    // Typed adjacency walks newest edges first, so the qualifying reply
    // is the first one the probe sees.
    g.create_rel(comment, post, "REPLY".into(), BTreeMap::new())
        .unwrap();
    g.commit_write();
    g
}

#[test]
fn boolean_count_stops_at_first_qualifying_binding() {
    let g = comment_reply_graph(true, Some(1), 40);
    let scanned = exec_cypher(
        &g,
        "MATCH (c:Comment)-[:CREATED]->(p:Person) \
         MATCH (c)-[:REPLY]->(:Post)-[:BY]->(p) \
         RETURN c.id AS id",
    );
    let expected = scanned.rows.iter().any(|row| !row[0].is_null());
    assert!(expected);

    let _ = take_neighbor_walks();
    let folded = exec_cypher(
        &g,
        "MATCH (c:Comment)-[:CREATED]->(p:Person) \
         MATCH (c)-[:REPLY]->(:Post)-[:BY]->(p) \
         RETURN count(DISTINCT c.id) > 0 AS hit",
    );
    let walks = take_neighbor_walks();
    assert_eq!(folded.rows, vec![vec![Value::Bool(true)]]);
    assert!(
        walks < 10,
        "existence probe kept walking after the first hit ({walks} walks)"
    );

    let at_least = exec_cypher(
        &g,
        "MATCH (c:Comment)-[:CREATED]->(p:Person) \
         MATCH (c)-[:REPLY]->(:Post)-[:BY]->(p) \
         RETURN count(DISTINCT c.id) >= 1 AS hit",
    );
    assert_eq!(at_least.rows, vec![vec![Value::Bool(true)]]);

    let exists = exec_cypher(
        &g,
        "MATCH (c:Comment) \
         RETURN EXISTS { \
           MATCH (c)-[:CREATED]->(p:Person), (c)-[:REPLY]->(:Post)-[:BY]->(p) \
         } AS hit",
    );
    assert_eq!(exists.rows, vec![vec![Value::Bool(true)]]);
}

#[test]
fn boolean_count_is_false_when_nothing_qualifies() {
    let g = comment_reply_graph(false, Some(1), 5);
    let folded = exec_cypher(
        &g,
        "MATCH (c:Comment)-[:CREATED]->(p:Person) \
         MATCH (c)-[:REPLY]->(:Post)-[:BY]->(p) \
         RETURN count(DISTINCT c.id) > 0 AS hit",
    );
    assert_eq!(folded.rows, vec![vec![Value::Bool(false)]]);
    let exists = exec_cypher(
        &g,
        "MATCH (c:Comment) \
         RETURN EXISTS { \
           MATCH (c)-[:CREATED]->(p:Person) \
           MATCH (c)-[:REPLY]->(:Post)-[:BY]->(p) \
         } AS hit",
    );
    assert_eq!(exists.rows, vec![vec![Value::Bool(false)]]);
}

#[test]
fn null_distinct_value_does_not_satisfy_boolean_count() {
    let g = comment_reply_graph(true, None, 0);
    let folded = exec_cypher(
        &g,
        "MATCH (c:Comment)-[:CREATED]->(p:Person) \
         MATCH (c)-[:REPLY]->(:Post)-[:BY]->(p) \
         RETURN count(DISTINCT c.id) > 0 AS hit",
    );
    assert_eq!(folded.rows, vec![vec![Value::Bool(false)]]);
}

/// The braided chain behind the quantified-path `EXISTS` blowup: a
/// chain of `n` segments with a two-hop bypass every 10 nodes. The
/// number of trails between two bound nodes grows exponentially in the
/// span, so an existence probe that enumerates trails pays millions of
/// hops where the reachability answer visits each node once.
fn braid(n: i64) -> Graph {
    let g = Graph::default();
    g.begin_write().unwrap();
    let mut ids = Vec::new();
    for k in 1..=n {
        ids.push(
            g.create_node(
                vec!["Seg".into()],
                BTreeMap::from([("id".into(), Value::Int(k))]),
            )
            .unwrap(),
        );
    }
    for k in 0..(n - 1) {
        g.create_rel(
            ids[k as usize],
            ids[(k + 1) as usize],
            "FLOWS_TO".into(),
            BTreeMap::new(),
        )
        .unwrap();
    }
    let mut k = 10;
    while k + 2 <= n {
        g.create_rel(
            ids[(k - 1) as usize],
            ids[(k + 1) as usize],
            "FLOWS_TO".into(),
            BTreeMap::new(),
        )
        .unwrap();
        k += 10;
    }
    g.commit_write();
    g
}

/// The verdict of `q` (a `RETURN count(*) AS n` query) and the total
/// store reads its PROFILE records, summed over clauses.
fn verdict_and_reads(g: &Graph, q: &str) -> (i64, u64) {
    use super::test_support::profiled;
    let rows = exec_cypher(g, q);
    let n = int_cell(&rows.rows[0][0]).expect("count row");
    let reads: u64 = profiled(g, q)
        .iter()
        .map(|r| r.reads.hops + r.reads.neighbor_walks + r.reads.node_reads)
        .sum();
    (n, reads)
}

/// Both `EXISTS` spellings of a quantified path between bound nodes
/// answer from the reachability search: the verdicts are the walk's,
/// and the store reads stay in the hundreds where trail enumeration
/// paid millions of hops (span 20 measured 12,156,732 hops before the
/// probe took the route; the no-match case 22,511,979).
#[test]
fn exists_quantified_path_on_braid_reads_stay_bounded() {
    let g = braid(300);
    for form in [
        "EXISTS { (a)-[:FLOWS_TO]->{0,200}(b) }",
        "EXISTS { MATCH (a)-[:FLOWS_TO]->{0,200}(b) }",
    ] {
        for (from, to, want) in [(1, 21, 1), (1, 41, 1), (1, 61, 1), (21, 1, 0)] {
            let q = format!(
                "MATCH (a:Seg {{id: {from}}}), (b:Seg {{id: {to}}}) WHERE {form} RETURN count(*) AS n"
            );
            let (n, reads) = verdict_and_reads(&g, &q);
            assert_eq!(n, want, "{q}");
            assert!(reads < 1_000, "{q} read {reads} store rows");
        }
    }
}

/// A five-node chain with one bypass: trails 1->5 have lengths 3 and
/// 4; 1->3 has lengths 1 (the bypass) and 2; no cycles.
fn chain_with_bypass() -> Graph {
    let g = Graph::default();
    g.begin_write().unwrap();
    let mut ids = Vec::new();
    for k in 1..=5 {
        ids.push(
            g.create_node(
                vec!["Seg".into()],
                BTreeMap::from([("id".into(), Value::Int(k))]),
            )
            .unwrap(),
        );
    }
    for (a, b) in [(1, 2), (2, 3), (3, 4), (4, 5), (1, 3)] {
        g.create_rel(
            ids[(a - 1) as usize],
            ids[(b - 1) as usize],
            "FLOWS_TO".into(),
            BTreeMap::new(),
        )
        .unwrap();
    }
    g.commit_write();
    g
}

/// Hand-enumerated verdicts on a five-node chain with one bypass
/// (trails 1->5: lengths 3 and 4; 1->3: lengths 1 and 2; no cycles).
#[test]
fn exists_quantified_path_small_graph_verdicts() {
    let g = chain_with_bypass();
    let verdict = |from: i64, to: i64, min: i64, max: i64| -> bool {
        let q = format!(
            "MATCH (a:Seg {{id: {from}}}), (b:Seg {{id: {to}}})              WHERE EXISTS {{ (a)-[:FLOWS_TO]->{{{min},{max}}}(b) }} RETURN count(*) AS n"
        );
        exec_cypher(&g, &q).rows[0][0] == Value::Int(1)
    };
    assert!(verdict(1, 5, 0, 200));
    assert!(!verdict(1, 5, 0, 2));
    assert!(verdict(1, 5, 3, 3));
    assert!(!verdict(1, 5, 2, 2));
    assert!(!verdict(5, 1, 0, 200));
    assert!(verdict(3, 3, 0, 200));
    assert!(!verdict(3, 3, 1, 200));
    assert!(verdict(1, 3, 2, 200));
    assert!(verdict(1, 3, 2, 2));
    assert!(!verdict(1, 2, 2, 200));
}

/// The probe's verdicts agree with full enumeration of the same
/// pattern (the plain `MATCH` count) across bounds and directions.
#[test]
fn exists_quantified_path_matches_full_enumeration() {
    let g = braid(30);
    for (from, to, min, max) in [
        (1, 21, 0, 200),
        (1, 21, 0, 10),
        (1, 21, 11, 200),
        (1, 11, 2, 9),
        (5, 25, 0, 200),
        (25, 5, 0, 200),
        (7, 7, 0, 200),
        (7, 7, 1, 200),
        (1, 30, 0, 26),
        (1, 30, 0, 27),
    ] {
        let exists = format!(
            "MATCH (a:Seg {{id: {from}}}), (b:Seg {{id: {to}}})              WHERE EXISTS {{ MATCH (a)-[:FLOWS_TO]->{{{min},{max}}}(b) }} RETURN count(*) AS n"
        );
        let enumerated = format!(
            "MATCH (a:Seg {{id: {from}}})-[:FLOWS_TO]->{{{min},{max}}}(b:Seg {{id: {to}}})              RETURN count(*) AS n"
        );
        let e = exec_cypher(&g, &exists).rows[0][0] == Value::Int(1);
        let m = exec_cypher(&g, &enumerated).rows[0][0] != Value::Int(0);
        assert_eq!(e, m, "span {from}->{to} bounds {{{min},{max}}}");
    }
}

/// A quantified path in a non-final pattern of an `EXISTS` body keeps
/// the walk's verdicts (its binding feeds the next pattern, so the
/// reachability reading is not taken for it).
#[test]
fn exists_quantified_path_in_nonfinal_pattern_keeps_verdicts() {
    let g = braid(90);
    let verdict = |a: i64, m: i64, b: i64| -> bool {
        let q = format!(
            "MATCH (a:Seg {{id: {a}}}), (m:Seg {{id: {m}}}), (b:Seg {{id: {b}}})              WHERE EXISTS {{ MATCH (a)-[:FLOWS_TO]->{{0,200}}(m), (m)-[:FLOWS_TO]->{{0,200}}(b) }}              RETURN count(*) AS n"
        );
        exec_cypher(&g, &q).rows[0][0] == Value::Int(1)
    };
    assert!(verdict(1, 31, 61));
    assert!(!verdict(1, 61, 31));
    assert!(verdict(1, 1, 61));
}

/// Outside existence, a selector-less quantified path still enumerates
/// every trail: the probe's route reading changes no plain `MATCH`.
#[test]
fn plain_quantified_match_still_enumerates_all_trails() {
    let g = braid(40);
    let count = |from: i64, to: i64| -> i64 {
        let q = format!(
            "MATCH (a:Seg {{id: {from}}})-[:FLOWS_TO]->{{0,200}}(b:Seg {{id: {to}}})              RETURN count(*) AS n"
        );
        int_cell(&exec_cypher(&g, &q).rows[0][0]).expect("count row")
    };
    // One usable bypass inside each span: 2 trails; two bypasses: 4.
    assert_eq!(count(1, 21), 2);
    assert_eq!(count(1, 31), 4);
}

/// A residual `WHERE` that reads the trail itself (`size(r)`) makes
/// the verdict depend on which trail is offered: from 1 to 3 the
/// shortest trail is the length-1 bypass, which the `WHERE` rejects,
/// while the length-2 trail through 2 satisfies it. The counted fold
/// must stay on the trail enumeration for such shapes — the
/// reachability reading would answer false. The two `EXISTS`
/// spellings below put the `WHERE` inside the body, which the probe
/// ladder declines outright, so they run on the subquery engine:
/// they guard the verdict only and pin nothing in the gate.
#[test]
fn exists_probe_where_reading_the_trail_keeps_the_walks_verdict() {
    let g = chain_with_bypass();
    let counted = |from: i64, to: i64| -> bool {
        let q = format!(
            "MATCH (a:Seg {{id: {from}}}), (b:Seg {{id: {to}}}) \
             MATCH (a)-[r:FLOWS_TO]->{{0,200}}(b) WHERE size(r) >= 2 \
             RETURN count(DISTINCT r) > 0 AS hit"
        );
        let _ = super::gpm::take_route_runs();
        let hit = exec_cypher(&g, &q).rows[0][0] == Value::Bool(true);
        assert_eq!(super::gpm::take_route_runs(), 0, "{q} took the route");
        hit
    };
    assert!(counted(1, 3));
    assert!(!counted(1, 2));
    for form in [
        "EXISTS { MATCH (a)-[r:FLOWS_TO]->{0,200}(b) WHERE size(r) >= 2 }",
        "EXISTS { (a)-[r:FLOWS_TO]->{0,200}(b) WHERE size(r) >= 2 }",
    ] {
        let q =
            format!("MATCH (a:Seg {{id: 1}}), (b:Seg {{id: 3}}) WHERE {form} RETURN count(*) AS n");
        let _ = super::gpm::take_route_runs();
        let n = exec_cypher(&g, &q).rows[0][0].clone();
        assert_eq!(super::gpm::take_route_runs(), 0, "{q} took the route");
        assert_eq!(n, Value::Int(1), "{q}");
    }
}

/// The residual half of the gate's reads check, pinned on its own:
/// the `WHERE` reads the trail but the counted expression reads
/// only `a`, bound in the entering row — so nothing but the
/// residual half can keep this shape off the route. (The counted
/// test above reads `r` in both places; either half alone would
/// decline it.)
#[test]
fn exists_probe_counted_where_reads_stay_off_the_route() {
    let g = chain_with_bypass();
    let q = "MATCH (a:Seg {id: 1}), (b:Seg {id: 3}) \
             MATCH (a)-[r:FLOWS_TO]->{0,200}(b) WHERE size(r) >= 2 \
             RETURN count(DISTINCT a) > 0 AS hit";
    let _ = super::gpm::take_route_runs();
    assert_eq!(
        exec_cypher(&g, q).rows[0][0],
        Value::Bool(true),
        "{q} lost the length-2 trail's verdict"
    );
    assert_eq!(super::gpm::take_route_runs(), 0, "{q} took the route");
}

/// The counted half of the gate's reads check, pinned on its own:
/// there is no `WHERE`, and the counted expression reads the
/// trail — so nothing but the counted half can keep this shape
/// off the route.
#[test]
fn exists_probe_counted_expr_reads_stay_off_the_route() {
    let g = chain_with_bypass();
    let q = "MATCH (a:Seg {id: 1}), (b:Seg {id: 3}) \
             MATCH (a)-[r:FLOWS_TO]->{0,200}(b) \
             RETURN count(DISTINCT CASE WHEN size(r) >= 2 THEN 1 END) > 0 AS hit";
    let _ = super::gpm::take_route_runs();
    assert_eq!(
        exec_cypher(&g, q).rows[0][0],
        Value::Bool(true),
        "{q} lost the length-2 trail's verdict"
    );
    assert_eq!(super::gpm::take_route_runs(), 0, "{q} took the route");
}

/// Only the probe's last pattern may take the reachability reading:
/// an earlier pattern's accepted binding feeds the next pattern's
/// walk, which may need a different trail than the shortest one.
/// Here the first pattern must take the two-hop trail a->x->m so the
/// second pattern can still use the direct edge a->m; routing the
/// first pattern would offer the direct edge, consume it, and answer
/// false.
#[test]
fn exists_probe_routes_only_the_last_pattern() {
    let g = Graph::default();
    g.begin_write().unwrap();
    let mut ids = Vec::new();
    for k in 1..=3 {
        ids.push(
            g.create_node(
                vec!["Seg".into()],
                BTreeMap::from([("id".into(), Value::Int(k))]),
            )
            .unwrap(),
        );
    }
    // a = 1, x = 2, m = 3: the direct edge, then the two-hop detour.
    for (a, b) in [(1, 3), (1, 2), (2, 3)] {
        g.create_rel(
            ids[(a - 1) as usize],
            ids[(b - 1) as usize],
            "FLOWS_TO".into(),
            BTreeMap::new(),
        )
        .unwrap();
    }
    g.commit_write();
    let q = "MATCH (a:Seg {id: 1}), (m:Seg {id: 3}) \
             WHERE EXISTS { MATCH (a)-[:FLOWS_TO]->{1,5}(m), (a)-[:FLOWS_TO]->{1,1}(m) } \
             RETURN count(*) AS n";
    let _ = super::gpm::take_route_runs();
    assert_eq!(exec_cypher(&g, q).rows, vec![vec![Value::Int(1)]]);
    assert_eq!(
        super::gpm::take_route_runs(),
        0,
        "a non-final pattern took the route"
    );
}

/// Start equals end with a positive minimum asks for a closed trail:
/// the reachability reading must find a cycle, not the zero-length
/// stay. This graph is a 1->2->3->1 cycle with a tail 3->4, so the
/// only closed trails run the full cycle, length 3 — the cases the
/// acyclic start-equals-end verdicts above cannot reach.
#[test]
fn exists_quantified_path_closed_trail_verdicts_on_a_cycle() {
    let g = Graph::default();
    g.begin_write().unwrap();
    let mut ids = Vec::new();
    for k in 1..=4 {
        ids.push(
            g.create_node(
                vec!["Seg".into()],
                BTreeMap::from([("id".into(), Value::Int(k))]),
            )
            .unwrap(),
        );
    }
    for (a, b) in [(1, 2), (2, 3), (3, 1), (3, 4)] {
        g.create_rel(
            ids[(a - 1) as usize],
            ids[(b - 1) as usize],
            "FLOWS_TO".into(),
            BTreeMap::new(),
        )
        .unwrap();
    }
    g.commit_write();
    for (from, to, min, max, want) in [
        (1, 1, 1, 200, true),
        (1, 1, 3, 3, true),
        (1, 1, 1, 2, false),
        (1, 1, 4, 200, false),
        (2, 2, 1, 200, true),
        (3, 3, 1, 200, true),
        (4, 4, 1, 200, false),
    ] {
        let exists = format!(
            "MATCH (a:Seg {{id: {from}}}), (b:Seg {{id: {to}}}) \
             WHERE EXISTS {{ (a)-[:FLOWS_TO]->{{{min},{max}}}(b) }} RETURN count(*) AS n"
        );
        let enumerated = format!(
            "MATCH (a:Seg {{id: {from}}})-[:FLOWS_TO]->{{{min},{max}}}(b:Seg {{id: {to}}}) \
             RETURN count(*) AS n"
        );
        let e = exec_cypher(&g, &exists).rows[0][0] == Value::Int(1);
        let m = exec_cypher(&g, &enumerated).rows[0][0] != Value::Int(0);
        assert_eq!(e, want, "span {from}->{to} bounds {{{min},{max}}}");
        assert_eq!(e, m, "span {from}->{to} bounds {{{min},{max}}}");
    }
    // The true closed-trail verdicts above are the route's: the
    // search, not the enumeration, answered them.
    let _ = super::gpm::take_route_runs();
    let q = "MATCH (a:Seg {id: 1}), (b:Seg {id: 1}) \
             WHERE EXISTS { (a)-[:FLOWS_TO]->{1,200}(b) } RETURN count(*) AS n";
    assert_eq!(exec_cypher(&g, q).rows[0][0], Value::Int(1));
    assert!(
        super::gpm::take_route_runs() > 0,
        "the closed-trail probe did not take the route"
    );
}
