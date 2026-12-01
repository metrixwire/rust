//! Reading sqlx's query events.
//!
//! sqlx (and SeaORM on top of it) reports every statement as a `tracing`
//! event with target `sqlx::query`. The application may already own the
//! global subscriber (its logger), which cannot be extended after the fact, so
//! a request is polled with a forwarding dispatcher as the scoped default:
//! every call goes on to the dispatcher that was in place — logs are exactly as
//! before — and query events are recorded on the way.
//!
//! With the `subscriber` feature, [`crate::tracing_layer`] added to a
//! tracing-subscriber registry does the reading instead, and no scoped
//! dispatcher is installed (needed by tracing-opentelemetry, whose span
//! extensions are only reachable through the registry itself).

use crate::source::Source;
use crate::trace;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Dispatch, Event, Metadata, Subscriber};

pub(crate) const SQLX_TARGET: &str = "sqlx::query";

pub(crate) fn is_ours(meta: &Metadata<'_>) -> bool {
    meta.target() == SQLX_TARGET && meta.is_event()
}

struct Forward {
    inner: Dispatch,
}

impl Subscriber for Forward {
    fn register_callsite(&self, meta: &'static Metadata<'static>) -> Interest {
        let inner = self.inner.register_callsite(meta);
        if meta.target() == SQLX_TARGET {
            Interest::always()
        } else {
            inner
        }
    }

    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        meta.target() == SQLX_TARGET || self.inner.enabled(meta)
    }

    // No max_level_hint: sqlx reports statements at DEBUG, whatever level the
    // application logs at. Callsites the application filters out stay cached
    // as disabled, so this costs one atomic load per disabled log statement.

    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        self.inner.new_span(attrs)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        self.inner.record(span, values)
    }

    fn record_follows_from(&self, span: &Id, follows: &Id) {
        self.inner.record_follows_from(span, follows)
    }

    fn event(&self, event: &Event<'_>) {
        if is_ours(event.metadata()) {
            on_sqlx_event(event);
        }
        if self.inner.enabled(event.metadata()) {
            self.inner.event(event) // also applies the inner event_enabled
        }
    }

    fn enter(&self, span: &Id) {
        self.inner.enter(span)
    }

    fn exit(&self, span: &Id) {
        self.inner.exit(span)
    }

    fn clone_span(&self, id: &Id) -> Id {
        self.inner.clone_span(id)
    }

    fn try_close(&self, id: Id) -> bool {
        self.inner.try_close(id)
    }

    fn current_span(&self) -> tracing_core::span::Current {
        self.inner.current_span()
    }
}

/// The dispatcher requests are polled with, or None when the application's
/// own subscriber already carries [`crate::tracing_layer`]. The dispatcher in
/// place at the first request is the one events are forwarded to.
pub(crate) fn request_dispatch() -> Option<&'static Dispatch> {
    static DISPATCH: OnceLock<Option<Dispatch>> = OnceLock::new();
    DISPATCH
        .get_or_init(|| {
            let inner = tracing::dispatcher::get_default(Dispatch::clone);
            if layer_installed(&inner) {
                return None;
            }
            Some(Dispatch::new(Forward { inner }))
        })
        .as_ref()
}

#[cfg(feature = "subscriber")]
fn layer_installed(d: &Dispatch) -> bool {
    d.is::<crate::subscriber::MetrixWireLayer>()
}

#[cfg(not(feature = "subscriber"))]
fn layer_installed(_: &Dispatch) -> bool {
    false
}

#[derive(Default)]
struct SqlxFields {
    summary: String,
    statement: String,
    rows_returned: Option<u64>,
    rows_affected: Option<u64>,
    elapsed: Option<f64>,
}

impl Visit for SqlxFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "summary" => self.summary = value.to_string(),
            "db.statement" => self.statement = value.to_string(),
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "rows_returned" => self.rows_returned = Some(value),
            "rows_affected" => self.rows_affected = Some(value),
            _ => {}
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        if value >= 0 {
            self.record_u64(field, value as u64)
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "elapsed_secs" {
            self.elapsed = Some(value);
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

/// Turn a `sqlx::query` event into a db_query span on the current request.
pub(crate) fn on_sqlx_event(event: &Event<'_>) {
    let Some(t) = trace::current() else { return };
    let mut f = SqlxFields::default();
    event.record(&mut f);
    let sql = if f.statement.trim().is_empty() {
        f.summary.trim()
    } else {
        f.statement.trim()
    };
    if sql.is_empty() {
        return;
    }
    let duration = Duration::from_secs_f64(f.elapsed.unwrap_or(0.0).max(0.0));
    let start = SystemTime::now().checked_sub(duration).unwrap_or_else(SystemTime::now);
    // rows_returned is the result-set size for reads; writes report 0 there.
    let rows = match (f.rows_returned, f.rows_affected) {
        (Some(r), _) if r > 0 => Some(r),
        (Some(0), Some(a)) if a > 0 => None,
        (r, _) => r,
    };
    trace::record_query(&t, sql, start, duration, rows, Source::capture());
}
