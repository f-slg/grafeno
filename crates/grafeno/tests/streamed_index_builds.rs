//! Index builds over many records stream: records are read a page at a time
//! and entries written in sorted runs, with the same entries, lookups and
//! refusals as a build that reads every record first. The thresholds are
//! lowered process-wide here, so these tests have a binary of their own.

use grafeno::{Grafeno, IndexDef, IndexRange, NewEdge, NewNode, stream_index_builds};
use serde_json::json;

/// Items with a code, a group (missing on every 50th), a name; edges
/// between consecutive items with a weight.
fn sample(db: &Grafeno, items: i64) {
    db.write(|tx| {
        let mut previous = None;
        for i in 0..items {
            let mut node = NewNode::new("Item")
                .prop("code", format!("C{i:05}"))
                .prop("name", format!("item number {}", i % 97));
            if i % 50 != 0 {
                node = node.prop("group", i % 37);
            }
            let id = tx.create_node("a", node)?;
            if let Some(previous) = previous {
                tx.create_edge("a", NewEdge::new(previous, "next", id).prop("w", i % 11))?;
            }
            previous = Some(id);
        }
        tx.create_node("a", NewNode::new("Other").prop("group", 1))?;
        Ok(())
    })
    .unwrap();
}

fn indexes() -> Vec<IndexDef> {
    let mut unique = IndexDef::new("Item", "code");
    unique.unique = true;
    unique.name = IndexDef::default_name("Item", "code", true);
    vec![
        IndexDef::new("Item", "group"),
        unique,
        IndexDef::composite("Item", &["group", "code"]),
        IndexDef::fuzzy("Item", "name"),
        IndexDef::on_edges("next", "w"),
    ]
}

/// Each index's entries, and the codes a few lookups find.
fn observe(db: &Grafeno) -> (Vec<(String, u64)>, Vec<Vec<String>>) {
    let read = db.begin_read().unwrap();
    let mut counts: Vec<(String, u64)> = read
        .indexes("a")
        .unwrap()
        .into_iter()
        .map(|info| (info.def.name, info.entries))
        .collect();
    counts.sort();
    let codes = |ids: Vec<grafeno::NodeId>| -> Vec<String> {
        let mut out: Vec<String> = ids
            .into_iter()
            .map(|id| {
                read.node("a", id).unwrap().unwrap().props["code"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        out.sort();
        out
    };
    let lookups = vec![
        codes(
            read.index_lookup("a", "Item_group", &IndexRange::Equal(json!(5)), 1_000)
                .unwrap(),
        ),
        codes(
            read.index_lookup(
                "a",
                "Item_code_unique",
                &IndexRange::Equal(json!("C01234")),
                5,
            )
            .unwrap(),
        ),
        codes(
            read.index_lookup(
                "a",
                "Item_group",
                &IndexRange::Between {
                    lower: std::ops::Bound::Included(json!(30)),
                    upper: std::ops::Bound::Included(json!(32)),
                },
                1_000,
            )
            .unwrap(),
        ),
    ];
    (counts, lookups)
}

fn build(db: &Grafeno) {
    db.write(|tx| {
        for def in indexes() {
            tx.create_index("a", def)?;
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn streamed_builds_match_builds_that_read_everything_first() {
    let dir = tempfile::tempdir().unwrap();
    let whole = Grafeno::open(dir.path().join("whole.redb")).unwrap();
    sample(&whole, 3_000);
    stream_index_builds(u64::MAX, 4_000_000);
    build(&whole);

    let streamed = Grafeno::open(dir.path().join("streamed.redb")).unwrap();
    sample(&streamed, 3_000);
    // Every index streams, in runs of 700 entries: several runs each.
    stream_index_builds(100, 700);
    build(&streamed);

    assert_eq!(observe(&streamed), observe(&whole));
    let (counts, lookups) = observe(&streamed);
    // 3,000 items, every 50th without a group; 2,999 edges.
    assert!(
        counts.contains(&("Item_group".to_owned(), 2_940)),
        "{counts:?}"
    );
    assert!(
        counts.contains(&("Item_code_unique".to_owned(), 3_000)),
        "{counts:?}"
    );
    assert!(counts.contains(&("next_w".to_owned(), 2_999)), "{counts:?}");
    assert_eq!(lookups[1], vec!["C01234".to_owned()]);
    let report = streamed.begin_read().unwrap().check("a").unwrap();
    assert!(report.is_ok(), "{report:?}");
    // The runs were merged and their table deleted with the build.
    assert!(no_build_runs(&streamed));
}

fn no_build_runs(db: &Grafeno) -> bool {
    !db.storage_tables()
        .unwrap()
        .tables
        .iter()
        .any(|(name, _)| name == "index_build_runs")
}

#[test]
fn a_streamed_unique_build_finds_a_duplicate_in_another_run() {
    let dir = tempfile::tempdir().unwrap();
    let db = Grafeno::open(dir.path().join("duplicate.redb")).unwrap();
    db.write(|tx| {
        for i in 0..2_000 {
            let code = if i == 3 || i == 1_990 {
                "SAME".to_owned()
            } else {
                format!("C{i}")
            };
            tx.create_node("a", NewNode::new("Item").prop("code", code))?;
        }
        Ok(())
    })
    .unwrap();
    stream_index_builds(100, 300);
    let mut unique = IndexDef::new("Item", "code");
    unique.unique = true;
    unique.name = "Item_code_unique".into();
    let refused = db
        .write(|tx| tx.create_index("a", unique.clone()))
        .unwrap_err();
    assert!(refused.to_string().contains("cannot make"), "{refused}");
    assert!(refused.to_string().contains("SAME"), "{refused}");
    assert!(db.begin_read().unwrap().indexes("a").unwrap().is_empty());
    assert!(no_build_runs(&db));

    // A key the index cannot hold on one item: refused the same way.
    let mut required = IndexDef::new("Item", "missing");
    required.required = true;
    required.unique = true;
    required.name = "Item_missing_key".into();
    let refused = db
        .write(|tx| tx.create_index("a", required.clone()))
        .unwrap_err();
    assert!(refused.to_string().contains("has no missing"), "{refused}");
}
