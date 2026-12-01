//! Polling a request's future inside its trace.

use crate::trace::{self, Trace};
use crate::{dispatch, memory, panic};
use std::future::Future;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

pin_project_lite::pin_project! {
    /// Each poll runs with the trace as the thread's current trace and the
    /// forwarding dispatcher as the scoped default, so whatever the request
    /// does while it runs — on whichever worker thread — lands on its trace.
    pub(crate) struct Scoped<F> {
        #[pin]
        fut: F,
        trace: Arc<Trace>,
    }
}

impl<F> Scoped<F> {
    pub fn new(fut: F, trace: Arc<Trace>) -> Self {
        Scoped { fut, trace }
    }
}

impl<F: Future> Future for Scoped<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.project();
        let trace = this.trace.clone();
        let fut = this.fut;
        let before = memory::thread_allocated();
        let result = trace::with_current(&trace, || {
            let poll = || catch_unwind(AssertUnwindSafe(|| fut.poll(cx)));
            match dispatch::request_dispatch() {
                Some(d) => tracing::dispatcher::with_default(d, poll),
                None => poll(),
            }
        });
        if memory::counting() {
            trace.add_alloc(memory::thread_allocated().wrapping_sub(before));
        }
        match result {
            Ok(p) => p,
            Err(payload) => {
                panic::record_payload(&trace, &*payload);
                trace.finish(trace::Finish {
                    status: 500,
                    response_bytes: 0,
                    failed: true,
                });
                resume_unwind(payload)
            }
        }
    }
}
