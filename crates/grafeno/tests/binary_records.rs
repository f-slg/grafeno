//! Binary node and edge records (phase 8 of the storage roadmap): with
//! compression on, records are stored as typed binary records once the
//! file holds envelopes; they read, export and digest exactly as JSON
//! would, and a migration to JSON brings every one back.

use grafeno::{
    Compression, Encoding, Grafeno, MigrationOptions, MigrationState, NewEdge, NewNode,
    OpenOptions, RunControl, TrainOptions,
};
use serde_json::json;

fn open(path: &std::path::Path, compression: Compression) -> Grafeno {
    Grafeno::open_with(
        path,
        &OpenOptions {
            compression,
            copy_before_upgrade: false,
            ..OpenOptions::default()
        },
    )
    .unwrap()
}

/// Nodes and edges with every kind of value JSON tells apart.
fn load(db: &Grafeno) {
    db.write(|tx| {
        let mut last = None;
        for i in 0..1_500i64 {
            let id = tx.create_node(
                "shop",
                NewNode::new(if i % 3 == 0 { "Item" } else { "Part" })
                    .prop("code", format!("C{i}"))
                    .prop("count", i - 700)
                    .prop("price", i as f64 / 4.0)
                    .prop("whole", 2.0)
                    .prop("big", u64::MAX - i as u64)
                    .prop("flag", i % 2 == 0)
                    .prop("none", serde_json::Value::Null)
                    .prop("nested", json!({"a": [1, 2.5, "x", {"b": null}], "ñ": "é"}))
                    .text(format!("item number {i} of the spring catalogue")),
            )?;
            if let Some(prev) = last {
                tx.create_edge(
                    "shop",
                    NewEdge::new(prev, "next", id).prop("weight", i as f64 / 10.0),
                )?;
            }
            last = Some(id);
        }
        Ok(())
    })
    .unwrap();
}

fn export(db: &Grafeno) -> Vec<String> {
    let mut out = Vec::new();
    db.begin_read()
        .unwrap()
        .export(&["shop".to_owned()], &mut out)
        .unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .filter(|line| !line.contains("\"header\""))
        .map(str::to_owned)
        .collect()
}

fn forms(db: &Grafeno) -> (usize, usize) {
    let read = db.begin_read().unwrap();
    let nodes = read.nodes_page("shop", None, None, usize::MAX).unwrap();
    let binary = nodes
        .iter()
        .filter(|n| read.node_record_form("shop", n.id).unwrap() == Some("binary"))
        .count();
    (binary, nodes.len() - binary)
}

#[test]
fn binary_records_read_as_json_and_go_back() {
    let dir = tempfile::tempdir().unwrap();
    // The reference: JSON throughout.
    let plain = open(&dir.path().join("plain.redb"), Compression::Off);
    load(&plain);
    let reference = export(&plain);
    assert_eq!(forms(&plain), (0, 1_500));

    // The same records into a compressing file: JSON until it holds an
    // envelope, then binary.
    let path = dir.path().join("packed.redb");
    let packed = open(&path, Compression::Auto);
    let lines: Vec<String> = {
        let mut out = Vec::new();
        plain
            .begin_read()
            .unwrap()
            .export(&["shop".to_owned()], &mut out)
            .unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    packed.import(lines.join("\n").as_bytes()).unwrap();
    packed.train_dictionaries(&TrainOptions::default()).unwrap();
    let plan = packed
        .plan_migration(&MigrationOptions {
            encoding: Some(Encoding::Compressed),
            verify: true,
            ..MigrationOptions::default()
        })
        .unwrap();
    packed.start_migration(&plan).unwrap();
    let exclusive = RunControl {
        exclusive: true,
        ..RunControl::default()
    };
    let done = packed.run_migration(&plan.id, &exclusive).unwrap();
    assert_eq!(done.state, MigrationState::Completed, "{done:?}");
    let (binary, json) = forms(&packed);
    assert_eq!((binary, json), (1_500, 0));
    assert_eq!(export(&packed), reference);
    assert!(packed.begin_read().unwrap().check("shop").unwrap().is_ok());
    // New writes are binary too.
    packed
        .write(|tx| tx.create_node("shop", NewNode::new("Item").prop("code", "late")))
        .unwrap();
    assert_eq!(forms(&packed).1, 0);
    // Reopened: the same.
    drop(packed);
    let packed = open(&path, Compression::Auto);
    let reopened = export(&packed);
    assert!(reference.iter().all(|line| reopened.contains(line)));

    // Back to JSON: every record, the digest unchanged.
    packed.set_compression(Compression::Off);
    let plan = packed
        .plan_migration(&MigrationOptions {
            encoding: Some(Encoding::Json),
            verify: true,
            ..MigrationOptions::default()
        })
        .unwrap();
    packed.start_migration(&plan).unwrap();
    let done = packed.run_migration(&plan.id, &exclusive).unwrap();
    assert_eq!(done.state, MigrationState::Completed, "{done:?}");
    assert_eq!(forms(&packed).0, 0);
    let back = export(&packed);
    assert!(reference.iter().all(|line| back.contains(line)));
}
