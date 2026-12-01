//! Panics inside a request: recorded with the panic site and the application
//! frames, then re-raised so the program behaves exactly as before.

use crate::source;
use crate::trace::{self, Trace};
use serde_json::json;
use std::any::Any;
use std::backtrace::Backtrace;

/// Chain a panic hook in front of the existing one (called once, at init).
pub(crate) fn install_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(t) = trace::current() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| record(&t, info)));
        }
        prev(info)
    }));
}

fn record(t: &Trace, info: &std::panic::PanicHookInfo<'_>) {
    let msg = payload_message(info.payload());
    let mut stack = format!("panic: {msg}");
    let site = info.location().map(|l| format!("{}:{}", l.file(), l.line()));
    if let Some(site) = &site {
        stack.push_str(&format!("\n    at {site}"));
    }
    let bt = Backtrace::force_capture();
    let mut n = 0;
    for (symbol, loc) in source::app_frames(&bt) {
        if n == 8 {
            break;
        }
        if site.as_deref().is_some_and(|s| loc.ends_with(s) || s.ends_with(&loc)) && n == 0 {
            continue;
        }
        stack.push_str(&format!("\n    at {} ({})", strip_hash(&symbol), loc));
        n += 1;
    }
    t.set_exception(json!({ "type": "panic", "message": msg, "stack": stack }));
}

/// Fallback when another hook replaced ours: the payload still names the panic.
pub(crate) fn record_payload(t: &Trace, payload: &(dyn Any + Send)) {
    if !t.has_exception() {
        let msg = payload_message(payload);
        t.set_exception(json!({ "type": "panic", "message": msg, "stack": format!("panic: {msg}") }));
    }
}

fn payload_message(p: &(dyn Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "Box<dyn Any>".to_string()
    }
}

/// "app::handler::h1a2b3c4d5e6f7a8b" -> "app::handler"
fn strip_hash(symbol: &str) -> &str {
    match symbol.rsplit_once("::h") {
        Some((head, hash)) if hash.len() == 16 && hash.chars().all(|c| c.is_ascii_hexdigit()) => head,
        _ => symbol,
    }
}
