//! Outbound HTTP spans for reqwest (feature `reqwest`).
//!
//! reqwest reports nothing on its own, so this is the one place the SDK needs
//! a line of setup — where the client is built:
//!
//! ```ignore
//! let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
//!     .with(metrixwire::reqwest::Middleware)
//!     .build();
//! ```

use crate::source::Source;
use crate::trace::{self, Span};
use serde_json::{json, Map};
use std::time::{Instant, SystemTime};

/// Records an `http_call` span (URL without the query string, status code)
/// for every request made while a traced request is running.
#[derive(Clone, Copy, Debug, Default)]
pub struct Middleware;

#[async_trait::async_trait]
impl reqwest_middleware::Middleware for Middleware {
    async fn handle(
        &self,
        req: ::reqwest::Request,
        extensions: &mut http::Extensions,
        next: reqwest_middleware::Next<'_>,
    ) -> reqwest_middleware::Result<::reqwest::Response> {
        crate::init();
        let Some(t) = trace::current() else {
            return next.run(req, extensions).await;
        };
        let mut url = req.url().clone();
        url.set_query(None);
        url.set_fragment(None);
        let _ = url.set_username("");
        let _ = url.set_password(None);
        let description = format!("{} {}", req.method(), url);
        let source = Source::capture();
        let (started_at, start) = (SystemTime::now(), Instant::now());
        let res = next.run(req, extensions).await;
        let meta = res.as_ref().ok().map(|r| {
            let mut m = Map::new();
            m.insert("statusCode".into(), json!(r.status().as_u16()));
            m
        });
        t.add_span(Span {
            kind: "http_call",
            description,
            start: started_at,
            duration: start.elapsed(),
            source,
            meta,
        });
        res
    }
}
