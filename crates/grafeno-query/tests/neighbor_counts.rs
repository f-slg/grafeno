//! Counting neighbors from the adjacency entries: `MATCH (a)-[:T]-(b)
//! RETURN a.x, count(b)` and `MATCH ()-[r:T]->() RETURN count(r)` give what
//! the full walk gives (labels of the counted end, retracted facts, times,
//! directions, groups, order and limits), without reading each neighbor.

use grafeno::Grafeno;
use grafeno_query::{Params, QueryResult, execute};

const NS: &str = "counts";

fn run(db: &Grafeno, query: &str) -> QueryResult {
    execute(db, NS, query, &Params::new()).unwrap_or_else(|e| panic!("{query}\n→ {e}"))
}

fn world() -> Grafeno {
    let db = Grafeno::in_memory().unwrap();
    run(
        &db,
        "UNWIND range(0, 9) AS i
         CREATE (:City {n: i, name: 'City ' + toString(i), region: ['Norte', 'Sur'][i % 2]})",
    );
    run(&db, "UNWIND range(0, 299) AS i CREATE (:Person {n: i})");
    run(&db, "UNWIND range(0, 39) AS i CREATE (:Company {n: i})");
    run(&db, "CREATE INDEX FOR (c:City) ON (c.n)");
    run(&db, "CREATE INDEX FOR (p:Person) ON (p.n)");
    run(&db, "CREATE INDEX FOR (c:Company) ON (c.n)");
    // People live in cities (some only for a while), companies too.
    run(
        &db,
        "UNWIND range(0, 299) AS i
         MATCH (p:Person {n: i}), (c:City {n: (i * 7) % 9})
         CREATE (p)-[:lives_in]->(c)",
    );
    run(
        &db,
        "UNWIND range(0, 49) AS i
         MATCH (p:Person {n: i}), (c:City {n: 9})
         CREATE (p)-[:lives_in {@valid_from: '2000-01-01', @valid_to: '2005-01-01'}]->(c)",
    );
    run(
        &db,
        "UNWIND range(0, 39) AS i
         MATCH (o:Company {n: i}), (c:City {n: i % 5})
         CREATE (o)-[:lives_in]->(c)",
    );
    run(
        &db,
        "UNWIND range(0, 99) AS i
         MATCH (a:Person {n: i}), (b:Person {n: (i * 3 + 1) % 300})
         CREATE (a)-[:knows]->(b)",
    );
    // Retracted facts are not seen.
    run(
        &db,
        "MATCH (p:Person)-[r:lives_in]->() WHERE p.n < 10 RETRACT r",
    );
    db
}

/// The query, and the same through the full walk (a `WITH` in between
/// keeps the shortcut away).
fn same(db: &Grafeno, fast: &str, walk: &str) {
    let a = run(db, fast);
    let b = run(db, walk);
    assert_eq!(a.columns, b.columns, "{fast}");
    assert_eq!(a.rows, b.rows, "{fast}\n{walk}");
    let profile = run(db, &format!("PROFILE {fast}"));
    let steps = format!("{:?}", profile.profile);
    assert!(
        steps.contains("adjacency entries"),
        "{fast} takes the shortcut: {steps}"
    );
}

#[test]
fn neighbors_are_counted_as_the_walk_counts_them() {
    let db = world();
    same(
        &db,
        "MATCH (p:Person)-[:lives_in]->(c:City) RETURN c.name, count(p) ORDER BY c.name",
        "MATCH (p:Person)-[:lives_in]->(c:City) WITH p, c RETURN c.name, count(p) ORDER BY c.name",
    );
    // No label on the counted end: companies count too.
    same(
        &db,
        "MATCH (c:City)<-[:lives_in]-(x) RETURN c.name AS city, count(*) AS n ORDER BY n DESC, city LIMIT 4",
        "MATCH (c:City)<-[:lives_in]-(x) WITH c, x RETURN c.name AS city, count(*) AS n ORDER BY n DESC, city LIMIT 4",
    );
    // Groups over several anchors.
    same(
        &db,
        "MATCH (p:Person)-[:lives_in]->(c:City) RETURN c.region, count(p) ORDER BY c.region",
        "MATCH (p:Person)-[:lives_in]->(c:City) WITH p, c RETURN c.region, count(p) ORDER BY c.region",
    );
    same(
        &db,
        "MATCH (p:Person)-[r:lives_in]->(c:City) WHERE c.region = 'Sur' RETURN count(r)",
        "MATCH (p:Person)-[r:lives_in]->(c:City) WHERE c.region = 'Sur' WITH r RETURN count(r)",
    );
    // Both directions, and the anchor written second.
    same(
        &db,
        "MATCH (a:Person)-[:knows]-(b) RETURN a.n, count(b) ORDER BY a.n LIMIT 20",
        "MATCH (a:Person)-[:knows]-(b) WITH a, b RETURN a.n, count(b) ORDER BY a.n LIMIT 20",
    );
    same(
        &db,
        "MATCH (b:Person)<-[:knows]-(a:Person {n: 5}) RETURN a.n, count(b)",
        "MATCH (b:Person)<-[:knows]-(a:Person {n: 5}) WITH a, b RETURN a.n, count(b)",
    );
    // A time: the facts valid then.
    same(
        &db,
        "MATCH (p:Person)-[:lives_in]->(c:City) VALID AT '2001-06-01' RETURN c.name, count(p) ORDER BY c.name",
        "MATCH (p:Person)-[:lives_in]->(c:City) VALID AT '2001-06-01' WITH p, c RETURN c.name, count(p) ORDER BY c.name",
    );
    // Ordered by the count itself.
    same(
        &db,
        "MATCH (c:City)<-[:lives_in]-(p) RETURN c.name, count(p) ORDER BY count(p) DESC, c.name LIMIT 3",
        "MATCH (c:City)<-[:lives_in]-(p) WITH c, p RETURN c.name, count(p) ORDER BY count(p) DESC, c.name LIMIT 3",
    );
    // Nothing found: a count of 0, or no groups.
    same(
        &db,
        "MATCH (c:City {n: 99})<-[:lives_in]-(p) RETURN count(p)",
        "MATCH (c:City {n: 99})<-[:lives_in]-(p) WITH p RETURN count(p)",
    );
    same(
        &db,
        "MATCH (c:City {n: 99})<-[:lives_in]-(p) RETURN c.name, count(p)",
        "MATCH (c:City {n: 99})<-[:lives_in]-(p) WITH c, p RETURN c.name, count(p)",
    );
    // The edges of a type in the namespace.
    same(
        &db,
        "MATCH ()-[r:lives_in]->() RETURN count(r)",
        "MATCH (a)-[r:lives_in]->(b) WITH r RETURN count(r)",
    );
    same(
        &db,
        "MATCH ()<-[r:knows|lives_in]-() RETURN count(*) AS facts",
        "MATCH (a)<-[r:knows|lives_in]-(b) WITH r RETURN count(*) AS facts",
    );
    let total = run(&db, "MATCH ()-[r:lives_in]->() RETURN count(r)");
    assert_eq!(
        total.rows[0][0],
        grafeno_query::Value::Int(300 + 50 + 40 - 20)
    );
}

/// What the shortcut does not cover still runs the full walk.
#[test]
fn other_shapes_take_the_walk() {
    let db = world();
    for query in [
        "MATCH (p:Person)-[:lives_in]->(c:City) RETURN c.name, count(DISTINCT p)",
        "MATCH (p:Person)-[:lives_in]->(c:City) RETURN c.name, p.n, count(*)",
        "MATCH (p:Person {n: 20})-[:lives_in]->(c:City) RETURN c.name, collect(p.n)",
        "MATCH (p:Person)-[:lives_in*1..2]->(c:City) RETURN c.name, count(p)",
    ] {
        let profile = run(&db, &format!("PROFILE {query}"));
        assert!(
            !format!("{:?}", profile.profile).contains("adjacency entries"),
            "{query}"
        );
    }
}

/// A LIMIT stops the last step once it has its rows: the same rows as the
/// full walk, in the same order.
#[test]
fn a_limit_stops_the_walk_early() {
    let db = world();
    for (fast, walk) in [
        (
            "MATCH (c:City {n: 0})<-[:lives_in]-(p) RETURN p.n LIMIT 5",
            "MATCH (c:City {n: 0})<-[:lives_in]-(p) WITH p RETURN p.n LIMIT 5",
        ),
        (
            "MATCH (c:City {n: 0})<-[:lives_in]-(p:Person) RETURN p.n SKIP 3 LIMIT 4",
            "MATCH (c:City {n: 0})<-[:lives_in]-(p:Person) WITH p RETURN p.n SKIP 3 LIMIT 4",
        ),
        (
            "MATCH (c:City)<-[:lives_in]-(p) WHERE p.n > 100 RETURN p.n LIMIT 6",
            "MATCH (c:City)<-[:lives_in]-(p) WHERE p.n > 100 WITH p RETURN p.n LIMIT 6",
        ),
    ] {
        let (a, b) = (run(&db, fast), run(&db, walk));
        assert_eq!(a.rows, b.rows, "{fast}");
        assert!(!a.rows.is_empty(), "{fast}");
    }
}
