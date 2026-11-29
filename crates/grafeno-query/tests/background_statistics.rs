//! Planner statistics of a large namespace are built on a thread of their
//! own: the query that asked plans without them and answers at once, and
//! closing the database stops the thread and closes the file cleanly, so it
//! opens again at once. The threshold is lowered process-wide here, so this
//! test has a binary of its own.

use grafeno::{Grafeno, IndexDef, NewNode, planner_stats_in_background};
use grafeno_query::{Params, execute};
use serde_json::json;

#[test]
fn statistics_build_in_the_background_and_closing_waits_for_them() {
    let dir = std::env::temp_dir().join(format!("grafeno-background-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("background.redb");
    planner_stats_in_background(100);
    for round in 0..3 {
        let db = Grafeno::open(&path).unwrap();
        if round == 0 {
            db.write(|tx| {
                tx.create_index("a", IndexDef::new("Item", "group"))?;
                for i in 0..5_000 {
                    tx.create_node("a", NewNode::new("Item").prop("group", i % 50))?;
                }
                Ok(())
            })
            .unwrap();
        }
        let result = execute(
            &db,
            "a",
            "MATCH (n:Item) WHERE n.group = 7 RETURN count(n)",
            &Params::new(),
        )
        .unwrap();
        assert_eq!(result.to_json()["rows"], json!([[100]]));
        // Dropped while the statistics may still be building: the next
        // round opens the same file right away.
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
