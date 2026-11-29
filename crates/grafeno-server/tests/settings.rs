//! A server's settings, changed with GQ (`SHOW SETTINGS`, `ALTER SERVER
//! SET/RESET`) by its owners, or in the file (`grafeno config set`): the
//! file keeps its comments, a value the server would not take is refused,
//! secrets are never shown, and the maintenance is taken at once.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use grafeno::Grafeno;
use grafeno_server::http::{AppState, router};
use grafeno_server::settings;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const OWNER: &str = "owner-secret";

const FILE: &str = "# The test server.
token = \"owner-secret\"

[storage]
# Kept as it is.
compression = \"auto\"
";

async fn query(app: &Router, key: &str, gq: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/default/query")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "query": gq }).to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[test]
fn the_file_is_edited_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("grafeno.toml");
    std::fs::write(&path, FILE).unwrap();
    settings::set(&path, "maintenance.window", &json!("07:00-09:00")).unwrap();
    settings::set(&path, "maintenance.compact", &json!("window")).unwrap();
    settings::set(&path, "indexing", &json!({ "mode": "hybrid" })).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("# The test server.") && text.contains("# Kept as it is."),
        "{text}"
    );
    assert_eq!(
        settings::get(&path, "maintenance.window").unwrap(),
        Some(json!("07:00-09:00"))
    );
    assert_eq!(
        settings::get(&path, "indexing.mode").unwrap(),
        Some(json!("hybrid"))
    );
    // Secrets are hidden, and not set here.
    assert_eq!(
        settings::get(&path, "token").unwrap(),
        Some(json!(settings::HIDDEN))
    );
    assert!(
        settings::list(&path)
            .unwrap()
            .contains(&("token".to_owned(), json!(settings::HIDDEN)))
    );
    assert!(settings::set(&path, "token", &json!("other")).is_err());
    // What the server would not take is refused, and the file stays.
    assert!(settings::set(&path, "maintenance.window", &json!("25:00-26:00")).is_err());
    assert!(settings::set(&path, "nonsense", &json!(1)).is_err());
    assert!(settings::set(&path, "maintenance.max_secs", &json!("soon")).is_err());
    assert_eq!(
        settings::get(&path, "maintenance.window").unwrap(),
        Some(json!("07:00-09:00"))
    );
    // Taken out, a section left empty goes too.
    assert!(settings::unset(&path, "indexing.mode").unwrap());
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("[indexing]")
    );
    assert!(!settings::unset(&path, "indexing.mode").unwrap());
}

#[tokio::test]
async fn owners_change_the_settings_with_gq() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("grafeno.toml");
    std::fs::write(&path, FILE).unwrap();
    let state = AppState::new(Arc::new(Grafeno::in_memory().unwrap()), Some(OWNER))
        .with_token_file(Some(path.clone()));
    let app = router(state.clone());

    let (status, shown) = query(&app, OWNER, "SHOW SETTINGS").await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(shown["columns"], json!(["key", "value"]));
    assert!(
        shown["rows"]
            .as_array()
            .unwrap()
            .contains(&json!(["token", settings::HIDDEN]))
    );

    // The maintenance is taken at once.
    let (status, set) = query(
        &app,
        OWNER,
        "ALTER SERVER SET maintenance = {compact: 'window', window: '07:00-09:00', maximum: true}",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["rows"][0][2], "now");
    assert_eq!(state.maintenance().window, Some("07:00-09:00".into()));
    assert!(state.maintenance().maximum);
    let (_, set) = query(
        &app,
        OWNER,
        "ALTER SERVER SET maintenance.window = '01:00-02:00'",
    )
    .await;
    assert_eq!(set["rows"][0][2], "now");
    assert_eq!(state.maintenance().window, Some("01:00-02:00".into()));
    // Anything else when the server restarts; in the file at once.
    let (_, set) = query(&app, OWNER, "ALTER SERVER SET changes.max_age_days = 3").await;
    assert_eq!(set["rows"][0][2], "when the server restarts");
    assert_eq!(
        settings::get(&path, "changes.max_age_days").unwrap(),
        Some(json!(3))
    );
    // Refused values change nothing.
    let (status, _) = query(&app, OWNER, "ALTER SERVER SET maintenance.window = 'never'").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(state.maintenance().window, Some("01:00-02:00".into()));
    // Reset: the default comes back (no section: every night, packed).
    let (_, reset) = query(&app, OWNER, "ALTER SERVER RESET maintenance").await;
    assert_eq!(reset["rows"][0][1], true);
    assert_eq!(state.maintenance().window, Some("03:00-05:00".into()));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("# Kept as it is.") && !text.contains("[maintenance]"),
        "{text}"
    );
    // A window alone keeps compaction on, and is checked.
    let (status, _) = query(
        &app,
        OWNER,
        "ALTER SERVER SET maintenance.window = '99:00-03:00'",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = query(
        &app,
        OWNER,
        "ALTER SERVER SET maintenance.window = '04:00-06:00'",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state.maintenance().window(), Ok(Some((240, 360))));
    let (_, _) = query(&app, OWNER, "ALTER SERVER SET maintenance.compact = 'off'").await;
    assert_eq!(state.maintenance().window(), Ok(None));
    let (status, _) = query(
        &app,
        OWNER,
        "ALTER SERVER SET maintenance.window = '24:00-01:00'",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    query(&app, OWNER, "ALTER SERVER RESET maintenance").await;

    // Only owners.
    let request = Request::builder()
        .method("POST")
        .uri("/v1/keys")
        .header(header::AUTHORIZATION, format!("Bearer {OWNER}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "name": "writer", "grants": [{"namespace": "default", "role": "admin"}] })
                .to_string(),
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let secret = serde_json::from_slice::<Value>(&bytes).unwrap()["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, body) = query(&app, &secret, "SHOW SETTINGS").await;
    assert_ne!(status, StatusCode::OK, "{body}");
    let (status, _) = query(
        &app,
        &secret,
        "ALTER SERVER SET maintenance.window = '05:00-06:00'",
    )
    .await;
    assert_ne!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_server_without_a_settings_file_says_so() {
    let app = router(AppState::new(
        Arc::new(Grafeno::in_memory().unwrap()),
        Some(OWNER),
    ));
    let (status, body) = query(&app, OWNER, "SHOW SETTINGS").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("settings file"), "{body}");
}
