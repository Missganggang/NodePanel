//! HTTPS and plain HTTP on the same port.
//!
//! People type addresses without `https://`, and subscription addresses from an older panel are
//! often plain HTTP. The first byte tells which one a connection is.

use axum::{
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use axum_server::{accept::Accept, tls_rustls::RustlsAcceptor};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::net::TcpStream;
use tokio_util::either::Either;
use tower::Service;

/// Marks requests that arrived without encryption.
#[derive(Clone, Copy)]
pub struct PlainHttp;

#[derive(Clone)]
pub struct Detect(pub RustlsAcceptor);

impl<S: Send + 'static> Accept<TcpStream, S> for Detect {
    type Stream = Either<<RustlsAcceptor as Accept<TcpStream, S>>::Stream, TcpStream>;
    type Service = Incoming<<RustlsAcceptor as Accept<TcpStream, S>>::Service, S>;
    type Future = Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        const TLS_HANDSHAKE: u8 = 0x16;
        let acceptor = self.0.clone();
        Box::pin(async move {
            let mut first = [0];
            tokio::time::timeout(Duration::from_secs(10), stream.peek(&mut first)).await??;
            if first[0] == TLS_HANDSHAKE {
                let (stream, service) = acceptor.accept(stream, service).await?;
                Ok((Either::Left(stream), Incoming::Tls(service)))
            } else {
                Ok((Either::Right(stream), Incoming::Plain(service)))
            }
        })
    }
}

/// The service of a connection, which knows how the connection came in.
#[derive(Clone)]
pub enum Incoming<T, P> {
    Tls(T),
    Plain(P),
}

impl<T, P, B> Service<axum::http::Request<B>> for Incoming<T, P>
where
    T: Service<axum::http::Request<B>>,
    P: Service<axum::http::Request<B>, Response = T::Response, Error = T::Error>,
{
    type Response = T::Response;
    type Error = T::Error;
    type Future = futures_util::future::Either<T::Future, P::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        match self {
            Self::Tls(service) => service.poll_ready(cx),
            Self::Plain(service) => service.poll_ready(cx),
        }
    }

    fn call(&mut self, mut request: axum::http::Request<B>) -> Self::Future {
        match self {
            Self::Tls(service) => futures_util::future::Either::Left(service.call(request)),
            Self::Plain(service) => {
                request.extensions_mut().insert(PlainHttp);
                futures_util::future::Either::Right(service.call(request))
            }
        }
    }
}

/// Sends browsers that came without encryption to the encrypted address.
pub async fn require_https(request: Request, next: Next) -> Response {
    if request.extensions().get::<PlainHttp>().is_none() {
        return next.run(request).await;
    }
    let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok());
    let path =
        request.extensions().get::<axum::extract::OriginalUri>().map_or(request.uri(), |u| &u.0);
    match host {
        Some(host) => Redirect::temporary(&format!("https://{host}{path}")).into_response(),
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}
