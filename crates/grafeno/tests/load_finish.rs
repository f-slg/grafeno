//! A load finishes by itself: once its records and indexes are in,
//! dictionaries are trained on what it brought, its values rewritten
//! compressed and the file compacted, every record reading as before.
//! A small load trains nothing and keeps the file's layout.

use grafeno::{Grafeno, ImportOptions, IndexDef, NewNode};

/// An export of `items` nodes with an index, the text of each, in `ns`.
fn export(items: i64, ns: &str) -> Vec<u8> {
    let source = Grafeno::in_memory().unwrap();
    source
        .write(|tx| {
            tx.create_index(ns, IndexDef::new("Item", "code"))?;
            for i in 0..items {
                tx.create_node(
                    ns,
                    NewNode::new("Item")
                        .prop("code", format!("C{i:06}"))
                        .prop("group", i % 13)
                        .prop("city", format!("city number {}", i % 40))
                        .text(format!(
                            "item {i} of the catalogue, kept in city {}",
                            i % 40
                        )),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let mut out = Vec::new();
    source
        .begin_read()
        .unwrap()
        .export(&[ns.to_owned()], &mut out)
        .unwrap();
    out
}

#[test]
fn a_bulk_load_ends_compressed_and_compacted() {
    let dir = tempfile::tempdir().unwrap();
    let db = Grafeno::open(dir.path().join("finish.redb")).unwrap();
    let dump = export(5_000, "a");
    let digest = |db: &Grafeno| {
        db.begin_read()
            .unwrap()
            .namespace_digest("a")
            .unwrap()
            .digest
    };
    // Loaded as it comes, then finished: every record, text and change
    // reads as before the finish.
    let stats = db
        .import_with(dump.as_slice(), &ImportOptions::bulk())
        .unwrap();
    let loaded = digest(&db);
    let finish = db.finish_load(&["a".to_owned()]).unwrap();
    assert_eq!(digest(&db), loaded);
    assert_eq!(stats.nodes, 5_000);
    assert!(finish.dictionaries > 0, "{finish:?}");
    assert!(finish.compressed >= 5_000, "{finish:?}");
    let compaction = finish.compaction.clone().expect("a file is compacted");
    assert!(compaction.after <= compaction.before, "{compaction:?}");

    let read = db.begin_read().unwrap();
    assert!(read.check("a").unwrap().is_ok());
    assert_eq!(
        read.index_lookup(
            "a",
            "Item_code",
            &grafeno::IndexRange::Equal(serde_json::json!("C001234")),
            5
        )
        .unwrap()
        .len(),
        1
    );
    // The values are compressed: the namespace has dictionaries.
    assert!(
        db.dictionaries()
            .unwrap()
            .iter()
            .any(|d| d.namespace == "a")
    );
}

#[test]
fn a_small_load_keeps_its_layout() {
    let dir = tempfile::tempdir().unwrap();
    let db = Grafeno::open(dir.path().join("small.redb")).unwrap();
    let before = db.layout().unwrap();
    let (stats, finish) = db
        .import_finished(export(50, "s").as_slice(), &ImportOptions::default())
        .unwrap();
    assert_eq!(stats.nodes, 50);
    assert_eq!(
        (finish.dictionaries, finish.compressed),
        (0, 0),
        "{finish:?}"
    );
    assert_eq!(db.layout().unwrap(), before);
    assert!(db.begin_read().unwrap().check("s").unwrap().is_ok());
}

#[test]
fn a_load_into_memory_is_not_compacted() {
    let db = Grafeno::in_memory().unwrap();
    let (_, finish) = db
        .import_finished(export(10, "m").as_slice(), &ImportOptions::default())
        .unwrap();
    assert!(finish.compaction.is_none());
}

#[test]
fn import_finished_does_the_same_in_one_call() {
    let dir = tempfile::tempdir().unwrap();
    let db = Grafeno::open(dir.path().join("one.redb")).unwrap();
    let (stats, finish) = db
        .import_finished(export(3_000, "b").as_slice(), &ImportOptions::bulk())
        .unwrap();
    assert_eq!(stats.nodes, 3_000);
    assert!(
        finish.dictionaries > 0 && finish.compressed >= 3_000,
        "{finish:?}"
    );
    assert!(db.begin_read().unwrap().check("b").unwrap().is_ok());
}
