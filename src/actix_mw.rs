//! actix-web middleware (feature `actix`).

use crate::scope::Scoped;
use crate::trace::{Finish, Trace};
use actix_web::body::{BodySize, MessageBody};
use actix_web::dev::{forward_ready, Service, ServiceRequest, ServiceResponse, Transform};
use actix_web::Error;
use futures_util::future::{ready, LocalBoxFuture, Ready};
use std::rc::Rc;

/// The MetrixWire middleware for actix-web:
///
/// ```ignore
/// App::new().wrap(metrixwire::actix())
/// ```
///
/// Traces are named after the matched resource pattern (`GET /users/{id}`).
pub fn actix() -> MetrixWireActix {
    crate::init();
    MetrixWireActix { _priv: () }
}

#[derive(Clone, Debug)]
pub struct MetrixWireActix {
    _priv: (),
}

impl<S, B> Transform<S, ServiceRequest> for MetrixWireActix
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error> + 'static,
    B: MessageBody + 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type InitError = ();
    type Transform = MetrixWireActixService<S>;
    type Future = Ready<Result<Self::Transform, Self::InitError>>;

    fn new_transform(&self, service: S) -> Self::Future {
        ready(Ok(MetrixWireActixService {
            service: Rc::new(service),
        }))
    }
}

pub struct MetrixWireActixService<S> {
    service: Rc<S>,
}

impl<S, B> Service<ServiceRequest> for MetrixWireActixService<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error> + 'static,
    B: MessageBody + 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Future = LocalBoxFuture<'static, Result<Self::Response, Self::Error>>;

    forward_ready!(service);

    fn call(&self, req: ServiceRequest) -> Self::Future {
        if !crate::init() {
            return Box::pin(self.service.call(req));
        }
        let method = req.method().as_str().to_string();
        let trace = Trace::new(&method, format!("{} {}", method, req.path()));
        if let Some(pattern) = req.match_pattern() {
            trace.set_route(format!("{method} {pattern}"));
        }
        {
            let headers = req.headers();
            let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
            let version = match req.version() {
                actix_web::http::Version::HTTP_10 => "1.0",
                actix_web::http::Version::HTTP_11 => "1.1",
                actix_web::http::Version::HTTP_2 => "2",
                actix_web::http::Version::HTTP_3 => "3",
                _ => "",
            };
            let secure = Some(req.connection_info().scheme() == "https");
            trace.set_visitor(crate::visitor::from_headers(
                get,
                req.peer_addr().map(|a| a.ip().to_string()),
                (!version.is_empty()).then_some(version),
                secure,
            ));
        }
        let fut = Scoped::new(self.service.call(req), trace.clone());
        Box::pin(async move {
            let res = fut.await;
            let (status, bytes) = match &res {
                Ok(r) => (
                    r.status().as_u16(),
                    match r.response().body().size() {
                        BodySize::Sized(n) => n,
                        _ => 0,
                    },
                ),
                Err(e) => (e.as_response_error().status_code().as_u16(), 0),
            };
            trace.finish(Finish {
                status,
                response_bytes: bytes,
                failed: false,
            });
            res
        })
    }
}
