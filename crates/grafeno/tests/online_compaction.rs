//! Online compaction (phase 11 of the storage roadmap): an open database
//! compacts in place, pass by pass; reads and writes that come meanwhile
//! wait for a pass and go on, never failing; a transaction left open makes
//! it stop at its time limit, not fail; and the file ends about as small
//! as a `vacuum` of the closed file makes it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use grafeno::{CompactOptions, Grafeno, NewNode};

/// A file with most of what it held deleted: free pages to give back.
fn fragmented(path: &std::path::Path) -> Grafeno {
    let db = Grafeno::open(path).unwrap();
    for round in 0..4 {
        db.write(|tx| {
            for i in 0..5_000 {
                tx.create_node(
                    &format!("ns{round}"),
                    NewNode::new("Item").prop("i", i).text(format!(
                        "item {i} of round {round}, with some words to index"
                    )),
                )?;
            }
            Ok(())
        })
        .unwrap();
    }
    for round in 0..3 {
        db.write(|tx| tx.drop_namespace(&format!("ns{round}")).map(|_| ()))
            .unwrap();
    }
    db
}

#[test]
fn an_open_file_shrinks_about_as_a_vacuum_would() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("online.redb");
    let db = fragmented(&path);
    let done = db.compact_online(&CompactOptions::default()).unwrap();
    assert!(done.finished, "{done:?}");
    let (before, after) = (done.before.unwrap(), done.after.unwrap());
    assert!(after * 2 < before, "{done:?}");
    assert_eq!(db.last_compaction().unwrap().1, done);
    let read = db.begin_read().unwrap();
    assert_eq!(
        read.nodes_page("ns3", None, None, usize::MAX)
            .unwrap()
            .len(),
        5_000
    );
    assert!(read.check("ns3").unwrap().is_ok());
    drop(read);
    drop(db);
    // A vacuum of the closed file gives back nothing more than a tenth.
    let offline = Grafeno::vacuum(&path).unwrap();
    assert!(
        offline.after * 10 >= offline.before * 9,
        "online {after}, vacuum afterwards {offline:?}"
    );
    // Reopened, the same.
    let db = Grafeno::open(&path).unwrap();
    assert!(db.begin_read().unwrap().check("ns3").unwrap().is_ok());
}

#[test]
fn reads_and_writes_wait_for_a_pass_and_never_fail() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(fragmented(&dir.path().join("busy.redb")));
    let stop = Arc::new(AtomicBool::new(false));
    let (reads, writes) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let mut workers = Vec::new();
    for _ in 0..3 {
        let (db, stop, reads) = (db.clone(), stop.clone(), reads.clone());
        workers.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let read = db.begin_read().unwrap();
                read.nodes_page("ns3", None, None, 50).unwrap();
                read.search_text("ns3", "item words", 5).unwrap();
                drop(read);
                reads.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }
    {
        let (db, stop, writes) = (db.clone(), stop.clone(), writes.clone());
        workers.push(std::thread::spawn(move || {
            let mut i = 0;
            while !stop.load(Ordering::Relaxed) {
                db.write(|tx| tx.create_node("busy", NewNode::new("Write").prop("i", i)))
                    .unwrap();
                writes.fetch_add(1, Ordering::Relaxed);
                i += 1;
            }
        }));
    }
    std::thread::sleep(Duration::from_millis(100));
    let done = db.compact_online(&CompactOptions::default()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    stop.store(true, Ordering::Relaxed);
    for worker in workers {
        worker.join().unwrap();
    }
    assert!(done.passes > 0 || done.finished, "{done:?}");
    assert!(reads.load(Ordering::Relaxed) > 0 && writes.load(Ordering::Relaxed) > 0);
    let read = db.begin_read().unwrap();
    assert_eq!(
        read.nodes_page("busy", None, None, usize::MAX)
            .unwrap()
            .len() as u64,
        writes.load(Ordering::Relaxed)
    );
    assert!(read.check("busy").unwrap().is_ok());
    assert!(read.check("ns3").unwrap().is_ok());
}

#[test]
fn a_read_left_open_stops_it_at_its_time_limit() {
    let dir = tempfile::tempdir().unwrap();
    let db = fragmented(&dir.path().join("held.redb"));
    let held = db.begin_read().unwrap();
    let done = db
        .compact_online(&CompactOptions {
            time_limit: Duration::from_millis(300),
            ..CompactOptions::default()
        })
        .unwrap();
    assert!(!done.finished);
    assert_eq!(done.passes, 0);
    assert!(done.stopped.unwrap().contains("transactions stayed open"));
    drop(held);
    let done = db.compact_online(&CompactOptions::default()).unwrap();
    assert!(done.finished, "{done:?}");
}

#[test]
fn in_memory_there_is_nothing_to_compact() {
    let db = Grafeno::in_memory().unwrap();
    let done = db.compact_online(&CompactOptions::default()).unwrap();
    assert!(done.finished && done.before.is_none());
}
