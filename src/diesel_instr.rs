//! Diesel queries and transactions (feature `diesel`), through Diesel's
//! default instrumentation, which every new connection picks up.

use crate::source::Source;
use crate::trace;
use diesel::connection::{
    get_default_instrumentation, set_default_instrumentation, Instrumentation, InstrumentationEvent,
};
use std::time::{Instant, SystemTime};

pub(crate) fn install() {
    // An instrumentation the application installed itself is left alone.
    if get_default_instrumentation().is_none() {
        let _ = set_default_instrumentation(|| Some(Box::new(DieselInstrumentation::default())));
    }
}

#[derive(Default)]
struct DieselInstrumentation {
    starts: Vec<(Instant, SystemTime)>,
}

impl Instrumentation for DieselInstrumentation {
    fn on_connection_event(&mut self, event: InstrumentationEvent<'_>) {
        match event {
            InstrumentationEvent::StartQuery { .. } => self.starts.push((Instant::now(), SystemTime::now())),
            InstrumentationEvent::FinishQuery { query, .. } => {
                let Some((start, started_at)) = self.starts.pop() else {
                    return;
                };
                let Some(t) = trace::current() else { return };
                // Display is "SQL -- binds: [...]": bound values never leave the app.
                let text = query.to_string();
                let sql = text.split(" -- binds: ").next().unwrap_or("").trim();
                // Transactions come from Diesel's own events below.
                if !sql.is_empty() && !trace::is_tx_control(sql) {
                    trace::record_query(&t, sql, started_at, start.elapsed(), None, Source::capture());
                }
            }
            InstrumentationEvent::BeginTransaction { depth, .. } if depth.get() == 1 => {
                if let Some(t) = trace::current() {
                    t.begin_tx(Source::capture());
                }
            }
            InstrumentationEvent::CommitTransaction { depth, .. }
            | InstrumentationEvent::RollbackTransaction { depth, .. }
                if depth.get() == 1 =>
            {
                if let Some(t) = trace::current() {
                    t.end_tx();
                }
            }
            _ => {}
        }
    }
}
