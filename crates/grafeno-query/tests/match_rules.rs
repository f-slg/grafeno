//! Match rules in GQ: declared, listed, trained and dropped by statements,
//! and used by `db.match`, with the Fellegi-Sunter model's bits.

use grafeno::Grafeno;
use grafeno_query::{Params, QueryResult, Value, execute};

const NS: &str = "people";

fn run(db: &Grafeno, query: &str) -> QueryResult {
    execute(db, NS, query, &Params::new()).unwrap_or_else(|e| panic!("{query}\n→ {e}"))
}

fn fails(db: &Grafeno, query: &str) -> String {
    match execute(db, NS, query, &Params::new()) {
        Ok(result) => panic!("{query} ran: {:?}", result.rows),
        Err(error) => error.message,
    }
}

fn people(db: &Grafeno) {
    run(
        db,
        "UNWIND range(0, 299) AS i
         CREATE (:Person {name: ['Ana', 'Luis', 'Rosa', 'Jorge', 'Elena'][i % 5] + ' ' +
                                ['Garcia', 'Lopez', 'Torres', 'Rojas', 'Quispe', 'Vargas'][(i / 5) % 6],
                          born: toString(1930 + (i * 37) % 80) + '-0' + toString(1 + i % 9) + '-1' + toString(i % 10),
                          city: ['Lima', 'Quito', 'Cusco'][i % 3], n: i})",
    );
    // Second records, with a typo, for one in ten.
    run(
        db,
        "MATCH (p:Person) WHERE p.n % 10 = 4
         CREATE (:Person {name: replace(p.name, 'a', 'e'), born: p.born, city: p.city, n: 1000 + p.n})",
    );
    run(db, "CREATE FUZZY INDEX FOR (p:Person) ON (p.name)");
    run(db, "CREATE INDEX FOR (p:Person) ON (p.born)");
}

#[test]
fn match_rules_are_declared_trained_and_used_in_gq() {
    let db = Grafeno::in_memory().unwrap();
    people(&db);
    let created = run(
        &db,
        "CREATE MATCH RULE FOR :Person {
           model: 'fellegi_sunter', same: 0.95, review: 0.5,
           fields: [{key: 'name', measure: 'jaro_winkler', weight: 1.5},
                    {key: 'name', measure: 'phonetic_es', weight: 0.5, bias: -0.5},
                    {key: 'born', measure: 'date', days: 365},
                    {key: 'city', measure: 'exact'}]}",
    );
    assert_eq!(created.columns, ["label", "rule"]);
    assert!(
        fails(
            &db,
            "CREATE MATCH RULE FOR :Person {fields: [{key: 'name', measure: 'exact'}]}"
        )
        .contains("OR REPLACE")
    );
    assert!(
        fails(
            &db,
            "CREATE OR REPLACE MATCH RULE FOR :Person {fields: [{key: 'name', measure: 'nope'}]}"
        )
        .contains("match rule")
    );
    let shown = run(&db, "SHOW MATCH RULES");
    assert_eq!(shown.rows.len(), 1);
    assert_eq!(shown.rows[0][0], Value::Str("Person".into()));

    // Trained (and stored): every field gets m and u.
    let trained = run(
        &db,
        "TRAIN MATCH RULE FOR :Person {sample: 150, random_pairs: 4000}",
    );
    let row = &trained.rows[0];
    let column = |name: &str| row[trained.columns.iter().position(|c| c == name).unwrap()].clone();
    assert_eq!(column("saved"), Value::Bool(true));
    assert_eq!(column("random_pairs"), Value::Int(4000));
    let rule = column("rule").to_json();
    for field in rule["fields"].as_array().unwrap() {
        assert_eq!(field["m"].as_array().unwrap().len(), 3, "{rule}");
        assert_eq!(field["u"].as_array().unwrap().len(), 3, "{rule}");
    }
    assert_eq!(run(&db, "SHOW MATCH RULES").rows[0][1].to_json(), rule);
    assert!(fails(&db, "TRAIN MATCH RULE FOR :Person {samples: 10}").contains("training options"));

    // db.match explains each field's level and bits.
    let found = run(
        &db,
        "MATCH (p:Person {n: 1004})
         CALL db.match('Person', {name: p.name, born: p.born, city: p.city}, 3)
         YIELD node, score, decision, fields, bits
         RETURN node.n, score, decision, bits, [f IN fields | f.level] AS levels",
    );
    let first = &found.rows[0];
    assert!(
        matches!(first[0], Value::Int(4) | Value::Int(1004)),
        "{first:?}"
    );
    assert!(
        matches!(first[3], Value::Float(bits) if bits > 0.0),
        "{first:?}"
    );
    assert!(
        matches!(&first[4], Value::List(levels) if levels.len() == 4),
        "{first:?}"
    );

    // Training without storing leaves the rule as it is; dropping it.
    let dry = run(
        &db,
        "TRAIN MATCH RULE FOR :Person {sample: 50, random_pairs: 500, seed: 9, save: false}",
    );
    assert_eq!(dry.rows[0][dry.columns.len() - 1], Value::Bool(false));
    assert_eq!(run(&db, "SHOW MATCH RULES").rows[0][1].to_json(), rule);
    assert_eq!(
        run(&db, "DROP MATCH RULE FOR :Person").rows[0][1],
        Value::Bool(true)
    );
    assert!(fails(&db, "DROP MATCH RULE FOR :Person").contains("IF EXISTS"));
    run(&db, "DROP MATCH RULE FOR :Person IF EXISTS");
    assert!(run(&db, "SHOW MATCH RULES").rows.is_empty());
    assert!(fails(&db, "TRAIN MATCH RULE FOR :Person").contains("no match rule"));
}

/// A rule's blocking passes get their indexes, shown as such and never
/// used by a query's plan.
#[test]
fn blocking_indexes_are_not_used_by_plans() {
    let db = Grafeno::in_memory().unwrap();
    people(&db);
    run(
        &db,
        "CREATE MATCH RULE FOR :Person {
           blocking: [['name'], {keys: ['phonetic_es(first_word(name))', 'year(born)'], limit: 50}],
           fields: [{key: 'name', measure: 'jaro_winkler'}, {key: 'born', measure: 'date'}]}",
    );
    let indexes = run(&db, "SHOW INDEXES");
    let kind = indexes.columns.iter().position(|c| c == "kind").unwrap();
    let blocking: Vec<_> = indexes
        .rows
        .iter()
        .filter(|row| row[kind] == Value::Str("blocking".into()))
        .map(|row| row[0].clone())
        .collect();
    assert_eq!(blocking.len(), 2, "{:?}", indexes.rows);
    let plan = run(
        &db,
        "EXPLAIN MATCH (p:Person) WHERE p.name = 'Ana Garcia' RETURN p",
    );
    assert!(
        !format!("{:?}", plan.rows).contains("_block_"),
        "{:?}",
        plan.rows
    );
    let found = run(
        &db,
        "CALL db.match('Person', {name: 'Ana Garcia', born: '1930-01-10'}, 5) YIELD node RETURN count(node)",
    );
    assert!(matches!(found.rows[0][0], Value::Int(n) if n > 0));
    run(&db, "DROP MATCH RULE FOR :Person");
    let indexes = run(&db, "SHOW INDEXES");
    assert!(
        indexes
            .rows
            .iter()
            .all(|row| row[kind] != Value::Str("blocking".into()))
    );
}
