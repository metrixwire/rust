//! # MetrixWire for Rust
//!
//! Zero-config APM: add the crate and one line on your router, set
//! `METRIXWIRE_KEY`, and every request, SQL query (sqlx, SeaORM, Diesel),
//! panic and — with one more line — outbound reqwest call is traced
//! automatically. There is no manual span API.
//!
//! ```ignore
//! // axum (feature "axum"), tonic or any tower server (feature "tower")
//! let app = Router::new().route("/users/{id}", get(user)).layer(metrixwire::layer());
//!
//! // actix-web (feature "actix")
//! App::new().wrap(metrixwire::actix())
//! ```
//!
//! Configuration comes from the environment: `METRIXWIRE_KEY` (required),
//! `METRIXWIRE_ENDPOINT` and `METRIXWIRE_ENABLED`. Monitoring never blocks or
//! breaks the application: traces are sent from a background thread with a
//! short timeout and every error is swallowed.

#![cfg_attr(
    not(any(feature = "tower", feature = "actix", feature = "reqwest", feature = "subscriber")),
    allow(dead_code)
)]

mod config;
mod dispatch;
mod memory;
mod panic;
mod scope;
mod source;
mod trace;
mod transport;
mod visitor;

#[cfg(feature = "actix")]
mod actix_mw;
#[cfg(feature = "diesel")]
mod diesel_instr;
#[cfg(feature = "reqwest")]
pub mod reqwest;
#[cfg(feature = "subscriber")]
mod subscriber;
#[cfg(feature = "tower")]
mod tower_mw;

pub use memory::CountingAllocator;

#[cfg(feature = "actix")]
pub use actix_mw::{actix, MetrixWireActix};
#[cfg(feature = "subscriber")]
pub use subscriber::{tracing_layer, MetrixWireLayer};
#[cfg(feature = "tower")]
pub use tower_mw::{layer, MetrixWireService, MetrixWireTowerLayer, ResponseBody, ResponseFuture};

use std::sync::OnceLock;
use std::time::Duration;

pub(crate) struct Sdk {
    pub transport: transport::Transport,
    /// Forward request context (client IP, user agent, …) with each trace.
    pub visitor: bool,
}

static SDK: OnceLock<Option<Sdk>> = OnceLock::new();

/// The SDK, initialized from the environment on first use; None when disabled.
pub(crate) fn sdk() -> Option<&'static Sdk> {
    SDK.get_or_init(|| {
        let cfg = config::Config::from_env();
        if !cfg.enabled {
            if cfg.api_key.is_empty() && config::parse_bool(std::env::var("METRIXWIRE_ENABLED").ok().as_deref(), true) {
                eprintln!("MetrixWire: no API key (METRIXWIRE_KEY) set — SDK disabled.");
            }
            return None;
        }
        Some(Sdk {
            visitor: cfg.visitor,
            transport: transport::Transport::new(cfg),
        })
    })
    .as_ref()
}

/// Start the SDK (idempotent). Called by every entry point.
pub(crate) fn init() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let Some(sdk) = sdk() else { return false };
        sdk.transport.start();
        panic::install_hook();
        #[cfg(feature = "diesel")]
        diesel_instr::install();
        unsafe {
            libc::atexit(flush_at_exit);
        }
        true
    })
}

/// Traces queued in the last seconds are sent when the process exits normally
/// (main returns, `std::process::exit`), for at most 3 seconds.
extern "C" fn flush_at_exit() {
    let _ = std::panic::catch_unwind(|| {
        if let Some(sdk) = SDK.get().and_then(Option::as_ref) {
            sdk.transport.flush(Some(Duration::from_secs(3)));
        }
    });
}
