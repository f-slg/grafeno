//! A load that answers once its records are in: the indexes it held back
//! are declared empty and built a chunk at a time afterwards, reads leaving
//! them out until they are done and writes keeping them up to date, so the
//! finished index is exactly what a build over the final data gives.

use std::sync::Arc;

use grafeno::{Grafeno, IndexDef, IndexRange, NewNode, Writer, WriterOptions};
use serde_json::json;

fn export(items: i64) -> Vec<u8> {
    let source = Grafeno::in_memory().unwrap();
    source
        .write(|tx| {
            let mut unique = IndexDef::new("Item", "code");
            unique.unique = true;
            unique.name = "Item_code_unique".into();
            tx.create_index("a", unique)?;
            tx.create_index("a", IndexDef::new("Item", "group"))?;
            for i in 0..items {
                tx.create_node(
                    "a",
                    NewNode::new("Item")
                        .prop("code", format!("C{i:05}"))
                        .prop("group", i % 7),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let mut out = Vec::new();
    source
        .begin_read()
        .unwrap()
        .export(&["a".to_owned()], &mut out)
        .unwrap();
    out
}

fn group_count(db: &Grafeno, group: i64) -> usize {
    db.begin_read()
        .unwrap()
        .index_lookup(
            "a",
            "Item_group",
            &IndexRange::Equal(json!(group)),
            1_000_000,
        )
        .unwrap()
        .len()
}

#[test]
fn indexes_build_in_the_background_while_writes_go_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Grafeno::open(dir.path().join("background.redb")).unwrap());
    let writer = Writer::new(db.clone(), WriterOptions::default());
    let (stats, loaded) = writer
        .import_in_background(export(30_000).as_slice(), 5_000)
        .unwrap();
    assert_eq!((stats.nodes, loaded), (30_000, vec!["a".to_owned()]));

    // The unique index is there; the other one is being built: listed as
    // such, left out of what reads use, and refused by name.
    let read = db.begin_read().unwrap();
    assert_eq!(read.pending_indexes("a").unwrap(), ["Item_group"]);
    let used: Vec<String> = read
        .index_defs("a")
        .unwrap()
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(used, ["Item_code_unique"]);
    assert_eq!(read.indexes("a").unwrap().len(), 2);
    assert!(
        read.index_lookup("a", "Item_group", &IndexRange::Equal(json!(3)), 10)
            .is_err()
    );
    drop(read);

    // Writes while it is built: new nodes, changed ones, deleted ones.
    let mut built = 0;
    loop {
        let step = db
            .write(|tx| tx.build_index_step("a", "Item_group", 200))
            .unwrap();
        let progress = step.expect("being built");
        built += 1;
        if built == 3 {
            let first: Vec<_> = db
                .begin_read()
                .unwrap()
                .nodes_with_label("a", "Item")
                .unwrap()
                .into_iter()
                .take(40)
                .collect();
            db.write(|tx| {
                for i in 0..500 {
                    tx.create_node("a", NewNode::new("Item").prop("group", 3).prop("late", i))?;
                }
                for (at, id) in first.iter().enumerate() {
                    if at % 2 == 0 {
                        let props = serde_json::from_value(json!({"group": 99})).unwrap();
                        tx.set_node_props("a", *id, props)?;
                    } else {
                        tx.delete_node("a", *id)?;
                    }
                }
                Ok(())
            })
            .unwrap();
        }
        if progress.finished {
            break;
        }
    }
    assert!(built > 10, "built in {built} steps");

    // Done: read, checked, and the same as the data says.
    let read = db.begin_read().unwrap();
    assert!(read.pending_indexes("a").unwrap().is_empty());
    assert!(
        read.check("a").unwrap().is_ok(),
        "{:?}",
        read.check("a").unwrap()
    );
    drop(read);
    // 30,000 / 7 rounded per group, the 500 late ones in group 3, 20 moved
    // to 99, 20 deleted (the first 40 by id: groups 0..6 in turn).
    assert_eq!(group_count(&db, 99), 20);
    let total: usize = (0..7).map(|g| group_count(&db, g)).sum::<usize>() + group_count(&db, 99);
    assert_eq!(total, 30_000 + 500 - 20);
}
