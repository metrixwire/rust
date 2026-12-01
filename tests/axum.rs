//! End-to-end: an axum app with the layer, a fake ingest endpoint, and the
//! application owning the global tracing subscriber.
#![cfg(feature = "axum")]

use axum::routing::get;
use axum::Router;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

/// A minimal HTTP/1.1 sink collecting POSTed bodies.
fn ingest() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let got = Arc::new(Mutex::new(Vec::new()));
    let sink = got.clone();
    std::thread::spawn(move || {
        for stream in l.incoming().flatten() {
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            sink.lock()
                .unwrap()
                .extend(v["traces"].as_array().unwrap().iter().cloned());
            let mut s = stream;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}");
        }
    });
    (url, got)
}

/// The application's own subscriber: counts its events.
struct AppLogger(Arc<AtomicUsize>);

impl tracing::Subscriber for AppLogger {
    fn enabled(&self, m: &tracing::Metadata<'_>) -> bool {
        m.target() == "app"
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, e: &tracing::Event<'_>) {
        if e.metadata().target() == "app" {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

async fn boom() -> &'static str {
    panic!("kaboom")
}

fn sqlx_event(sql: &str, rows: u64, secs: f64) {
    tracing::event!(target: "sqlx::query", tracing::Level::DEBUG, summary = sql, db.statement = "", rows_affected = 0u64, rows_returned = rows, elapsed_secs = secs);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn traces_requests_queries_and_panics() {
    let (url, got) = ingest();
    std::env::set_var("METRIXWIRE_KEY", "mw_test");
    std::env::set_var("METRIXWIRE_ENDPOINT", &url);
    let app_events = Arc::new(AtomicUsize::new(0));
    tracing::subscriber::set_global_default(AppLogger(app_events.clone())).unwrap();

    let app = Router::new()
        .route(
            "/users/{id}",
            get(|| async {
                tracing::info!(target: "app", "handling");
                sqlx_event("SELECT * FROM users", 3, 0.01);
                tokio::task::yield_now().await; // possibly resumes on another worker
                sqlx_event("SELECT 1", 1, 0.0);
                sqlx_event("COMMIT", 0, 0.0);
                "hello"
            }),
        )
        .route("/boom", get(boom))
        .layer(metrixwire::layer());

    let res = app
        .clone()
        .oneshot(http::Request::get("/users/7").body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(&body[..], b"hello");

    // The panic must reach the caller unchanged.
    let joined = tokio::spawn(app.oneshot(http::Request::get("/boom").body(axum::body::Body::empty()).unwrap())).await;
    assert!(joined.unwrap_err().is_panic());

    // Outside a request nothing is recorded.
    sqlx_event("SELECT 'outside'", 1, 0.0);

    for _ in 0..80 {
        if got.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let traces = got.lock().unwrap().clone();
    assert_eq!(traces.len(), 2, "{traces:#?}");
    let user = traces
        .iter()
        .find(|t| t["route"] == "GET /users/{id}")
        .expect("route from MatchedPath");
    assert_eq!(user["status"], "success");
    assert_eq!(user["meta"]["responseBytes"], 5);
    let spans = user["spans"].as_array().unwrap();
    let kinds: Vec<String> = spans
        .iter()
        .map(|s| format!("{}:{}", s["type"].as_str().unwrap(), s["description"].as_str().unwrap()))
        .collect();
    assert_eq!(
        kinds,
        [
            "db_query:SELECT * FROM users",
            "db_query:SELECT 1",
            "custom:DB transaction"
        ]
    );
    assert_eq!(spans[0]["meta"]["rowCount"], 3);
    assert_eq!(spans[2]["meta"]["kind"], "transaction");

    let boom = traces.iter().find(|t| t["route"] == "GET /boom").unwrap();
    assert_eq!(boom["status"], "error");
    assert_eq!(boom["meta"]["exception"]["message"], "kaboom");
    assert!(boom["meta"]["exception"]["stack"]
        .as_str()
        .unwrap()
        .contains("tests/axum.rs"));

    // The application's own subscriber still saw its log line.
    assert_eq!(app_events.load(Ordering::SeqCst), 1);
}
