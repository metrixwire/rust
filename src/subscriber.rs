//! Reading sqlx events through the application's tracing-subscriber registry
//! (feature `subscriber`).

use crate::dispatch;
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// A tracing-subscriber layer that reads sqlx's query events. Only needed if
/// you use tracing-opentelemetry or tracing-error, which must see the
/// registry itself; add it to your subscriber and let `sqlx::query` events
/// through your filter:
///
/// ```ignore
/// tracing_subscriber::registry()
///     .with(tracing_subscriber::EnvFilter::new("info,sqlx::query=debug"))
///     .with(tracing_subscriber::fmt::layer())
///     .with(metrixwire::tracing_layer())
///     .init();
/// ```
pub fn tracing_layer() -> MetrixWireLayer {
    crate::init();
    MetrixWireLayer { _priv: () }
}

#[derive(Clone, Debug)]
pub struct MetrixWireLayer {
    _priv: (),
}

impl<S: Subscriber> Layer<S> for MetrixWireLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if dispatch::is_ours(event.metadata()) {
            dispatch::on_sqlx_event(event);
        }
    }
}
