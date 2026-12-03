//! The trace model and the "current trace" of the running request.
//!
//! A request's future is polled with its trace installed in a thread-local
//! (see [`crate::scope`]), so anything that runs during the poll — a sqlx
//! query event, a Diesel query, a panic — finds the trace it belongs to.

use crate::config::MAX_SPANS;
use crate::source::Source;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub(crate) struct Span {
    pub kind: &'static str,
    pub description: String,
    pub start: SystemTime,
    pub duration: Duration,
    pub source: Source,
    pub meta: Option<Map<String, Value>>,
}

#[derive(Default)]
struct State {
    route: Option<String>,
    spans: Vec<Span>,
    exception: Option<Value>,
    tx_starts: Vec<(Instant, SystemTime, Source)>,
    // Index of the first span after the last transaction ended.
    tx_mark: usize,
    alloc_bytes: u64,
    visitor: Option<Value>,
    finished: bool,
}

pub(crate) struct Trace {
    method: String,
    fallback_route: String,
    started_at: SystemTime,
    start: Instant,
    start_rss: u64,
    state: Mutex<State>,
}

pub(crate) struct Finish {
    pub status: u16,
    pub response_bytes: u64,
    pub failed: bool,
}

impl Trace {
    /// `fallback_route` is used when no router reports the matched route.
    pub fn new(method: &str, fallback_route: String) -> Arc<Trace> {
        Arc::new(Trace {
            method: method.to_string(),
            fallback_route,
            started_at: SystemTime::now(),
            start: Instant::now(),
            start_rss: crate::memory::rss_bytes(),
            state: Mutex::new(State::default()),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn add_span(&self, span: Span) {
        let mut s = self.state();
        if !s.finished && s.spans.len() < MAX_SPANS {
            s.spans.push(span);
        }
    }

    /// Keep the first route reported (the router that matched the request).
    pub fn set_route(&self, route: String) {
        let mut s = self.state();
        if s.route.is_none() && !route.is_empty() {
            s.route = Some(route);
        }
    }

    /// Raw request facts (client IP, user agent, …); the collector enriches them.
    pub fn set_visitor(&self, visitor: Option<Value>) {
        if visitor.is_some() && crate::sdk().is_some_and(|s| s.visitor) {
            self.state().visitor = visitor;
        }
    }

    pub fn set_exception(&self, exc: Value) {
        let mut s = self.state();
        if s.exception.is_none() {
            s.exception = Some(exc);
        }
    }

    pub fn has_exception(&self) -> bool {
        self.state().exception.is_some()
    }

    pub fn add_alloc(&self, bytes: u64) {
        self.state().alloc_bytes += bytes;
    }

    pub fn begin_tx(&self, source: Source) {
        self.state().tx_starts.push((Instant::now(), SystemTime::now(), source));
    }

    /// End the innermost transaction. sqlx sends BEGIN without reporting it,
    /// so a COMMIT without a known start is measured from the first query
    /// since the previous transaction ended.
    pub fn end_tx(&self) {
        let mut s = self.state();
        let (duration, started_at, source) = match s.tx_starts.pop() {
            Some((start, started_at, source)) => (start.elapsed(), started_at, source),
            None => {
                let mark = s.tx_mark;
                let Some(first) = s.spans.iter().skip(mark).find(|sp| sp.kind == "db_query") else {
                    return;
                };
                let started_at = first.start;
                let duration = SystemTime::now().duration_since(started_at).unwrap_or_default();
                (duration, started_at, Source::None)
            }
        };
        let mut meta = Map::new();
        meta.insert("kind".into(), json!("transaction"));
        if !s.finished && s.spans.len() < MAX_SPANS {
            s.spans.push(Span {
                kind: "custom",
                description: "DB transaction".into(),
                start: started_at,
                duration,
                source,
                meta: Some(meta),
            });
        }
        s.tx_mark = s.spans.len();
    }

    /// Close the trace and hand it to the transport. Only the first call counts.
    pub fn finish(&self, f: Finish) {
        let duration = self.start.elapsed();
        let (route, spans, exception, alloc, visitor) = {
            let mut s = self.state();
            if s.finished {
                return;
            }
            s.finished = true;
            (
                s.route.take().unwrap_or_else(|| self.fallback_route.clone()),
                std::mem::take(&mut s.spans),
                s.exception.take(),
                s.alloc_bytes,
                s.visitor.take(),
            )
        };
        let memory_bytes = if crate::memory::counting() {
            alloc
        } else {
            crate::memory::rss_bytes().saturating_sub(self.start_rss)
        };
        let status = if f.status >= 500 || f.failed || exception.is_some() {
            "error"
        } else {
            "success"
        };
        let trace = TraceData {
            route,
            method: self.method.clone(),
            started_at: self.started_at,
            duration,
            status,
            status_code: f.status,
            spans,
            memory_mb: (memory_bytes as f64 / (1024.0 * 1024.0)).round() as u64,
            response_bytes: f.response_bytes,
            exception,
            visitor,
        };
        if let Some(sdk) = crate::sdk() {
            sdk.transport.enqueue_lazy(trace);
        }
    }
}

/// A finished trace, serialized on the transport thread (source locations are
/// resolved there, off the request path).
pub(crate) struct TraceData {
    route: String,
    method: String,
    started_at: SystemTime,
    duration: Duration,
    status: &'static str,
    /// The HTTP response status; 0 when there is none (jobs, gRPC).
    status_code: u16,
    spans: Vec<Span>,
    memory_mb: u64,
    response_bytes: u64,
    exception: Option<Value>,
    visitor: Option<Value>,
}

impl TraceData {
    pub fn into_json(self) -> Value {
        let spans: Vec<Value> = self
            .spans
            .into_iter()
            .map(|s| {
                let mut m = Map::new();
                m.insert("type".into(), json!(s.kind));
                m.insert("description".into(), json!(s.description));
                m.insert("startedAt".into(), json!(iso(s.start)));
                m.insert("durationMs".into(), json!(ms(s.duration)));
                if let Some(loc) = s.source.resolve() {
                    m.insert("sourceLocation".into(), json!(loc));
                }
                if let Some(meta) = s.meta {
                    if !meta.is_empty() {
                        m.insert("meta".into(), Value::Object(meta));
                    }
                }
                Value::Object(m)
            })
            .collect();
        let mut meta = Map::new();
        if self.status_code > 0 {
            meta.insert("statusCode".into(), json!(self.status_code));
        }
        if self.memory_mb > 0 {
            meta.insert("memoryMb".into(), json!(self.memory_mb));
        }
        if self.response_bytes > 0 {
            meta.insert("responseBytes".into(), json!(self.response_bytes));
        }
        if let Some(exc) = self.exception {
            meta.insert("exception".into(), exc);
        }
        if let Some(v) = self.visitor {
            meta.insert("visitor".into(), v);
        }
        let mut out = json!({
            "route": self.route,
            "method": self.method,
            "startedAt": iso(self.started_at),
            "durationMs": ms(self.duration),
            "status": self.status,
            "spans": spans,
        });
        if !meta.is_empty() {
            out["meta"] = Value::Object(meta);
        }
        out
    }
}

fn ms(d: Duration) -> u64 {
    (d.as_secs_f64() * 1000.0).round() as u64
}

/// ISO 8601 UTC with milliseconds, e.g. 2026-07-15T10:00:00.000Z.
pub(crate) fn iso(t: SystemTime) -> String {
    let ms_total = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let (secs, millis) = (ms_total.div_euclid(1000), ms_total.rem_euclid(1000));
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if mo <= 2 { 1 } else { 0 };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}.{millis:03}Z")
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Trace>>> = const { RefCell::new(None) };
}

/// The trace of the request being polled on this thread.
pub(crate) fn current() -> Option<Arc<Trace>> {
    CURRENT.try_with(|c| c.borrow().clone()).ok().flatten()
}

/// Install `trace` as current for the duration of `f`, restoring the previous one.
pub(crate) fn with_current<R>(trace: &Arc<Trace>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<Trace>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            let _ = CURRENT.try_with(|c| *c.borrow_mut() = prev);
        }
    }
    let prev = CURRENT
        .try_with(|c| c.borrow_mut().replace(trace.clone()))
        .ok()
        .flatten();
    let _restore = Restore(prev);
    f()
}

/// BEGIN / COMMIT / ROLLBACK / SAVEPOINT / RELEASE: transaction control, not a query.
#[cfg(feature = "diesel")]
pub(crate) fn is_tx_control(sql: &str) -> bool {
    let verb = sql
        .trim_start()
        .split(|c: char| c.is_whitespace() || c == ';')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(
        verb.as_str(),
        "BEGIN" | "START" | "COMMIT" | "END" | "ROLLBACK" | "SAVEPOINT" | "RELEASE"
    )
}

/// Record a db_query span on the current trace.
pub(crate) fn record_query(
    trace: &Trace,
    sql: &str,
    start: SystemTime,
    duration: Duration,
    rows: Option<u64>,
    source: Source,
) {
    let verb = sql
        .trim_start()
        .split(|c: char| c.is_whitespace() || c == ';')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let rest = sql.trim_start()[verb.len()..].trim_start().to_ascii_uppercase();
    match verb.as_str() {
        "BEGIN" | "START" if verb == "BEGIN" || rest.starts_with("TRANSACTION") => {
            trace.begin_tx(source);
            return;
        }
        "COMMIT" | "END" => {
            trace.end_tx();
            return;
        }
        "ROLLBACK" if !rest.starts_with("TO") => {
            trace.end_tx();
            return;
        }
        "SAVEPOINT" | "RELEASE" | "ROLLBACK" => return,
        _ => {}
    }
    let meta = rows.map(|r| {
        let mut m = Map::new();
        m.insert("rowCount".into(), json!(r));
        m
    });
    trace.add_span(Span {
        kind: "db_query",
        description: sql.to_string(),
        start,
        duration,
        source,
        meta,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_format() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_millis(1_784_109_600_123);
        assert_eq!(iso(t), "2026-07-15T10:00:00.123Z");
        assert_eq!(iso(SystemTime::UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
    }
}
