//! Best-effort application `file:line` for spans.
//!
//! In debug builds a backtrace is captured (cheap: frames only) and resolved
//! on the transport thread, off the request path. The first frame that is not
//! in the standard library, a registry/git dependency or this SDK is the
//! application's. Release builds usually carry no line tables, so nothing is
//! captured there.

use std::backtrace::Backtrace;

pub(crate) enum Source {
    None,
    Backtrace(Box<Backtrace>),
}

impl Source {
    pub fn capture() -> Source {
        if cfg!(debug_assertions) {
            Source::Backtrace(Box::new(Backtrace::force_capture()))
        } else {
            Source::None
        }
    }

    pub fn resolve(self) -> Option<String> {
        match self {
            Source::None => None,
            Source::Backtrace(bt) => app_frames(&bt).into_iter().next().map(|(_, loc)| short(&loc)),
        }
    }
}

/// (symbol, "file:line") of the application frames, outermost last.
pub(crate) fn app_frames(bt: &Backtrace) -> Vec<(String, String)> {
    let text = bt.to_string();
    let mut out = Vec::new();
    let mut symbol = String::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(loc) = t.strip_prefix("at ") {
            if is_app_file(loc) {
                // "path:line:col" -> "path:line"
                let loc = match loc.rsplit_once(':') {
                    Some((head, col)) if col.chars().all(|c| c.is_ascii_digit()) => head,
                    _ => loc,
                };
                out.push((symbol.clone(), loc.to_string()));
            }
        } else if let Some((_, sym)) = t.split_once(": ") {
            symbol = sym.to_string();
        }
    }
    out
}

fn is_app_file(loc: &str) -> bool {
    let sdk_dir = env!("CARGO_MANIFEST_DIR");
    !(loc.starts_with("/rustc/")
        || loc.contains("/.cargo/registry/")
        || loc.contains("/.cargo/git/")
        || loc.contains("/rustlib/")
        || loc.starts_with(sdk_dir))
}

/// The last two path components plus the line, e.g. "src/main.rs:42".
pub(crate) fn short(loc: &str) -> String {
    let parts: Vec<&str> = loc.split('/').collect();
    if parts.len() > 2 {
        parts[parts.len() - 2..].join("/")
    } else {
        loc.to_string()
    }
}
