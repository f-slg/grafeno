//! Online compaction (docs/roadmap/STORAGE_AND_INDEXING_OPTIMIZATION.md,
//! phase 11): a file with most of what it held deleted, compacted while
//! readers and a writer keep working, against a `vacuum` of a copy of the
//! closed file. Reports the file before and after, the passes and the
//! longest one, and what the requests saw: how many, how many failed, and
//! their latencies before and during the compaction.
//!
//! `cargo run --release -p grafeno --example online_compaction` (`NODES=n`,
//! `CSV=path`)

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use grafeno::{CompactOptions, Grafeno, NewNode};

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn percentile(samples: &mut [f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(f64::total_cmp);
    samples[((samples.len() - 1) as f64 * p) as usize]
}

/// Latencies (ms) of reads and writes in a phase.
#[derive(Default)]
struct Seen {
    reads: Vec<f64>,
    writes: Vec<f64>,
}

fn main() {
    let nodes: usize = std::env::var("NODES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200_000);
    let dir =
        std::env::temp_dir().join(format!("grafeno-online-compaction-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("online.redb");
    let db = Arc::new(Grafeno::open(&path).unwrap());
    // Four namespaces, three of them dropped: free pages all over.
    for round in 0..4 {
        for chunk in (0..nodes / 4).collect::<Vec<_>>().chunks(10_000) {
            db.write(|tx| {
                for &i in chunk {
                    tx.create_node(
                        &format!("ns{round}"),
                        NewNode::new("Item")
                            .prop("i", i as i64)
                            .prop("code", format!("C{round}-{i}"))
                            .text(format!(
                                "item {i} of round {round}, a text long enough to be indexed and stored apart"
                            )),
                    )?;
                }
                Ok(())
            })
            .unwrap();
        }
    }
    for round in 0..3 {
        db.write(|tx| tx.drop_namespace(&format!("ns{round}")).map(|_| ()))
            .unwrap();
    }
    db.flush().unwrap();

    // Readers and a writer, timing every request.
    let stop = Arc::new(AtomicBool::new(false));
    let compacting = Arc::new(AtomicBool::new(false));
    let failures = Arc::new(AtomicU64::new(0));
    let before = Arc::new(Mutex::new(Seen::default()));
    let during = Arc::new(Mutex::new(Seen::default()));
    let mut workers = Vec::new();
    for reader in 0..4 {
        let (db, stop, compacting, failures, before, during) = (
            db.clone(),
            stop.clone(),
            compacting.clone(),
            failures.clone(),
            before.clone(),
            during.clone(),
        );
        workers.push(std::thread::spawn(move || {
            let mut k = reader;
            while !stop.load(Ordering::Relaxed) {
                let started = Instant::now();
                let ok = db.begin_read().and_then(|read| {
                    read.nodes_page("ns3", None, None, 20)?;
                    read.search_text("ns3", &format!("item {k} round"), 5)?;
                    Ok(())
                });
                let ms = started.elapsed().as_secs_f64() * 1e3;
                if ok.is_err() {
                    failures.fetch_add(1, Ordering::Relaxed);
                }
                let seen = if compacting.load(Ordering::Relaxed) {
                    &during
                } else {
                    &before
                };
                seen.lock().unwrap().reads.push(ms);
                k += 7;
                std::thread::sleep(Duration::from_millis(2));
            }
        }));
    }
    {
        let (db, stop, compacting, failures, before, during) = (
            db.clone(),
            stop.clone(),
            compacting.clone(),
            failures.clone(),
            before.clone(),
            during.clone(),
        );
        workers.push(std::thread::spawn(move || {
            let mut i = 0i64;
            while !stop.load(Ordering::Relaxed) {
                let started = Instant::now();
                let ok = db.write(|tx| tx.create_node("live", NewNode::new("Write").prop("i", i)));
                let ms = started.elapsed().as_secs_f64() * 1e3;
                if ok.is_err() {
                    failures.fetch_add(1, Ordering::Relaxed);
                }
                let seen = if compacting.load(Ordering::Relaxed) {
                    &during
                } else {
                    &before
                };
                seen.lock().unwrap().writes.push(ms);
                i += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
        }));
    }
    std::thread::sleep(Duration::from_secs(3));
    compacting.store(true, Ordering::Relaxed);
    let done = db.compact_online(&CompactOptions::default()).unwrap();
    compacting.store(false, Ordering::Relaxed);
    // Stopped at once: a write after the compaction finds no free page and
    // grows the file (redb grows it by doubling), which would hide what the
    // compaction left.
    stop.store(true, Ordering::Relaxed);
    for worker in workers {
        worker.join().unwrap();
    }
    assert!(db.begin_read().unwrap().check("ns3").unwrap().is_ok());

    let (mut b, mut d) = (before.lock().unwrap(), during.lock().unwrap());
    let line = |name: &str, samples: &mut Vec<f64>| {
        format!(
            "{name}: {} requests, p50 {:.2} ms, p99 {:.2} ms, max {:.1} ms",
            samples.len(),
            percentile(samples, 0.5),
            percentile(samples, 0.99),
            percentile(samples, 1.0)
        )
    };
    println!(
        "file {:.1} MiB -> {:.1} MiB online in {:.1} s ({} passes, longest {} ms, finished {})",
        mib(done.before.unwrap()),
        mib(done.after.unwrap()),
        done.millis as f64 / 1e3,
        done.passes,
        done.longest_pass_ms,
        done.finished
    );
    println!("before, {}", line("reads", &mut b.reads));
    println!("before, {}", line("writes", &mut b.writes));
    println!("during, {}", line("reads", &mut d.reads));
    println!("during, {}", line("writes", &mut d.writes));
    println!("failed requests: {}", failures.load(Ordering::Relaxed));
    if let Ok(csv) = std::env::var("CSV") {
        let row = |phase: &str, kind: &str, samples: &mut Vec<f64>| {
            format!(
                "{phase},{kind},{},{:.3},{:.3},{:.3}\n",
                samples.len(),
                percentile(samples, 0.5),
                percentile(samples, 0.99),
                percentile(samples, 1.0)
            )
        };
        let mut out = format!(
            "nodes,file_before_mib,file_after_mib,passes,longest_pass_ms,seconds,failed\n{nodes},{:.2},{:.2},{},{},{:.2},{}\n\nphase,kind,requests,p50_ms,p99_ms,max_ms\n",
            mib(done.before.unwrap()),
            mib(done.after.unwrap()),
            done.passes,
            done.longest_pass_ms,
            done.millis as f64 / 1e3,
            failures.load(Ordering::Relaxed)
        );
        out += &row("before", "reads", &mut b.reads);
        out += &row("before", "writes", &mut b.writes);
        out += &row("during", "reads", &mut d.reads);
        out += &row("during", "writes", &mut d.writes);
        std::fs::write(csv, out).unwrap();
    }
    drop(b);
    drop(d);
    drop(db);
    // What a vacuum of the closed file still gives back.
    let offline = Grafeno::vacuum(&path).unwrap();
    println!(
        "a vacuum of the closed file afterwards: {:.1} -> {:.1} MiB",
        mib(offline.before),
        mib(offline.after)
    );
    if let Ok(csv) = std::env::var("CSV") {
        let mut out = std::fs::read_to_string(&csv).unwrap();
        out.push_str(&format!(
            "\nvacuum_closed_before_mib,vacuum_closed_after_mib\n{:.2},{:.2}\n",
            mib(offline.before),
            mib(offline.after)
        ));
        std::fs::write(csv, out).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}
