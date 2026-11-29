//! A bulk import through the server answers once its records are in: they
//! can be read and written at once, while its indexes are built and the
//! load is finished (dictionaries, compressed values, a compacted file) in
//! the background.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use grafeno::{Grafeno, IndexDef, NewNode};
use grafeno_server::http::{AppState, router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(app: &Router, method: &str, uri: &str, body: Body) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn query(app: &Router, gq: &str) -> Value {
    let (status, body) = send(
        app,
        "POST",
        "/v1/a/query",
        Body::from(json!({ "query": gq }).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{gq}: {body}");
    body
}

fn export(items: i64) -> Vec<u8> {
    let source = Grafeno::in_memory().unwrap();
    source
        .write(|tx| {
            tx.create_index("a", IndexDef::new("Item", "group"))?;
            tx.create_index("a", IndexDef::new("Item", "city"))?;
            for i in 0..items {
                tx.create_node(
                    "a",
                    NewNode::new("Item")
                        .prop("code", format!("C{i:05}"))
                        .prop("group", i % 7)
                        .prop("city", format!("city number {}", i % 40)),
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

#[tokio::test(flavor = "multi_thread")]
async fn a_bulk_import_answers_with_its_records_in_and_finishes_behind() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Grafeno::open(dir.path().join("load.redb")).unwrap());
    let app = router(AppState::new(db.clone(), None));
    let (status, body) = send(
        &app,
        "POST",
        "/v1/import?bulk=true",
        Body::from(export(6_000)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["nodes"].clone(), body["finishing"].clone()),
        (json!(6000), json!(true))
    );

    // At once: every record can be read and written, whatever the indexes.
    let counted = query(&app, "MATCH (n:Item) WHERE n.group = 3 RETURN count(n)").await;
    assert_eq!(counted["rows"], json!([[857]]));
    query(
        &app,
        "CREATE (:Item {code: 'late', group: 3, city: 'city number 1'})",
    )
    .await;

    // Behind: the indexes come online, then the namespace gets dictionaries.
    let started = Instant::now();
    loop {
        let indexes = query(&app, "SHOW INDEXES").await;
        let building = indexes["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row.as_array().unwrap().contains(&json!("building")));
        let finished = !building && !db.dictionaries().unwrap().is_empty();
        if finished {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{indexes}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let counted = query(&app, "MATCH (n:Item) WHERE n.group = 3 RETURN count(n)").await;
    assert_eq!(counted["rows"], json!([[858]]));
    assert!(db.begin_read().unwrap().check("a").unwrap().is_ok());
}
