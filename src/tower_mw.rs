//! tower Layer: axum, tonic, hyper and every tower-based server.

use crate::scope::Scoped;
use crate::trace::{Finish, Trace};
use bytes::Buf;
use http::{Request, Response};
use http_body::{Body, Frame, SizeHint};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

/// The MetrixWire layer. Add it once, on the router:
///
/// ```ignore
/// let app = Router::new().route("/users/{id}", get(user)).layer(metrixwire::layer());
/// ```
///
/// With axum, `Router::layer` runs after routing, so traces are named after
/// the matched route (`GET /users/{id}`). Adding the layer twice is harmless.
pub fn layer() -> MetrixWireTowerLayer {
    crate::init();
    MetrixWireTowerLayer { _priv: () }
}

#[derive(Clone, Debug)]
pub struct MetrixWireTowerLayer {
    _priv: (),
}

impl<S> tower_layer::Layer<S> for MetrixWireTowerLayer {
    type Service = MetrixWireService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        MetrixWireService { inner }
    }
}

#[derive(Clone, Debug)]
pub struct MetrixWireService<S> {
    inner: S,
}

/// Marks a request already traced by an outer MetrixWire layer.
#[derive(Clone)]
struct Traced(Arc<Trace>);

impl<S, ReqB, ResB> tower_service::Service<Request<ReqB>> for MetrixWireService<S>
where
    S: tower_service::Service<Request<ReqB>, Response = Response<ResB>>,
    ResB: Body,
{
    type Response = Response<ResponseBody<ResB>>;
    type Error = S::Error;
    type Future = ResponseFuture<S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<ReqB>) -> Self::Future {
        let route = matched_route(&req);
        if let Some(Traced(outer)) = req.extensions().get::<Traced>() {
            // An outer layer traces this request; only name it.
            if let Some(r) = route {
                outer.set_route(format!("{} {}", req.method(), r));
            }
            return ResponseFuture {
                inner: Inner::Passthrough {
                    fut: self.inner.call(req),
                },
            };
        }
        if !crate::init() {
            return ResponseFuture {
                inner: Inner::Passthrough {
                    fut: self.inner.call(req),
                },
            };
        }
        let grpc = is_grpc(req.headers());
        let method = if grpc {
            "GRPC".to_string()
        } else {
            req.method().as_str().to_string()
        };
        let trace = Trace::new(&method, format!("{} {}", method, req.uri().path()));
        if let Some(r) = route.filter(|_| !grpc) {
            trace.set_route(format!("{method} {r}"));
        }
        if !grpc {
            trace.set_visitor(visitor_of(&req));
        }
        req.extensions_mut().insert(Traced(trace.clone()));
        ResponseFuture {
            inner: Inner::Traced {
                fut: Scoped::new(self.inner.call(req), trace.clone()),
                trace: Some(trace),
            },
        }
    }
}

/// Who sent the request, from its headers (and the peer address when a layer
/// above put one in the extensions).
fn visitor_of<B>(req: &Request<B>) -> Option<serde_json::Value> {
    let headers = req.headers();
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let version = match req.version() {
        http::Version::HTTP_09 => "0.9",
        http::Version::HTTP_10 => "1.0",
        http::Version::HTTP_11 => "1.1",
        http::Version::HTTP_2 => "2",
        http::Version::HTTP_3 => "3",
        _ => "",
    };
    let secure = req.uri().scheme_str().map(|s| s == "https");
    crate::visitor::from_headers(get, None, (!version.is_empty()).then_some(version), secure)
}

#[cfg(feature = "axum")]
fn matched_route<B>(req: &Request<B>) -> Option<String> {
    req.extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|m| m.as_str().to_string())
}

#[cfg(not(feature = "axum"))]
fn matched_route<B>(_: &Request<B>) -> Option<String> {
    None
}

pin_project_lite::pin_project! {
    pub struct ResponseFuture<F> {
        #[pin]
        inner: Inner<F>,
    }
}

pin_project_lite::pin_project! {
    #[project = InnerProj]
    enum Inner<F> {
        Traced { #[pin] fut: Scoped<F>, trace: Option<Arc<Trace>> },
        Passthrough { #[pin] fut: F },
    }
}

impl<F, B, E> Future for ResponseFuture<F>
where
    F: Future<Output = Result<Response<B>, E>>,
    B: Body,
{
    type Output = Result<Response<ResponseBody<B>>, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.project().inner.project() {
            InnerProj::Passthrough { fut } => fut
                .poll(cx)
                .map(|r| r.map(|res| res.map(|b| ResponseBody::new(b, None, 0)))),
            InnerProj::Traced { fut, trace } => match fut.poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(Ok(res)) => {
                    let status = res.status().as_u16();
                    let failed = grpc_failed(res.headers());
                    Poll::Ready(Ok(res.map(|b| {
                        let mut body = ResponseBody::new(b, trace.take(), status);
                        body.failed = failed;
                        body
                    })))
                }
                Poll::Ready(Err(e)) => {
                    if let Some(t) = trace.take() {
                        t.finish(Finish {
                            status: 500,
                            response_bytes: 0,
                            failed: true,
                        });
                    }
                    Poll::Ready(Err(e))
                }
            },
        }
    }
}

pin_project_lite::pin_project! {
    /// The response body, counted as it streams out. The trace closes when the
    /// body ends (or is dropped, if the client goes away).
    pub struct ResponseBody<B> {
        #[pin]
        inner: B,
        trace: Option<Arc<Trace>>,
        status: u16,
        bytes: u64,
        failed: bool,
    }

    impl<B> PinnedDrop for ResponseBody<B> {
        fn drop(this: Pin<&mut Self>) {
            let this = this.project();
            if let Some(t) = this.trace.take() {
                t.finish(Finish { status: *this.status, response_bytes: *this.bytes, failed: *this.failed });
            }
        }
    }
}

impl<B> ResponseBody<B> {
    fn new(inner: B, trace: Option<Arc<Trace>>, status: u16) -> Self {
        ResponseBody {
            inner,
            trace,
            status,
            bytes: 0,
            failed: false,
        }
    }
}

fn is_grpc(headers: &http::HeaderMap) -> bool {
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/grpc"))
}

/// gRPC reports failures in `grpc-status` (headers or trailers), not the HTTP
/// status: Unknown, Unimplemented, Internal, Unavailable and DataLoss count as
/// errors, like every other MetrixWire SDK.
fn grpc_failed(headers: &http::HeaderMap) -> bool {
    matches!(
        headers.get("grpc-status").and_then(|v| v.to_str().ok()),
        Some("2" | "12" | "13" | "14" | "15")
    )
}

impl<B: Body> Body for ResponseBody<B> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.project();
        let res = this.inner.poll_frame(cx);
        match &res {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    *this.bytes += data.remaining() as u64;
                } else if let Some(trailers) = frame.trailers_ref() {
                    *this.failed |= grpc_failed(trailers);
                }
            }
            Poll::Ready(None) => {
                if let Some(t) = this.trace.take() {
                    t.finish(Finish {
                        status: *this.status,
                        response_bytes: *this.bytes,
                        failed: *this.failed,
                    });
                }
            }
            _ => {}
        }
        res
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
