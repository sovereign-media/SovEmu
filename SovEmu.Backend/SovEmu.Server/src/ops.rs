//! Operational routes and safeguards: health, security headers and response compression
//! (sign-in throttling is `sovemu_identity`'s), and the span and duration of every request
//! (metrics are OpenTelemetry's, `sovemu_ops::telemetry`).

use std::time::Instant;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use tower_http::compression::Predicate;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType};

use opentelemetry::KeyValue;
use tracing::Instrument;
use tracing::field::Empty;

use sovemu_api::AppState;

pub(crate) async fn health(State(state): State<AppState>) -> Response {
    match sqlx::query_scalar::<_, i64>("SELECT 1").fetch_one(&state.db).await {
        Ok(_) => "ok".into_response(),
        Err(e) => {
            tracing::error!(error = %e, "health check failed");
            (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response()
        }
    }
}

/// Compresses responses (gzip or Brotli, as the client accepts): the GraphQL API's JSON and the
/// web client's scripts and styles. Not images, videos or anything tiny, which compress poorly or
/// not at all.
pub(crate) fn compression() -> tower_http::compression::CompressionLayer<impl Predicate> {
    let predicate = DefaultPredicate::new().and(NotForContentType::const_new("video/"));
    tower_http::compression::CompressionLayer::new().compress_when(predicate)
}

/// Headers every response carries.
pub(crate) async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "same-origin"),
        (
            "permissions-policy",
            "gamepad=(self), fullscreen=(self), camera=(), microphone=(), geolocation=()",
        ),
    ] {
        headers.entry(name).or_insert(HeaderValue::from_static(value));
    }
    response
}

/// Runs each API request in a `request` span (exported as the server span of its trace) and
/// records its duration. A route layer, so the route is the pattern (`/media/games/{id}/{kind}`),
/// never a path with ids in it.
pub(crate) async fn trace_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "unmatched".to_owned(), |p| p.as_str().to_owned());
    let span = tracing::info_span!(
        "request",
        otel.name = %format!("{method} {route}"),
        otel.kind = "server",
        http.request.method = %method,
        http.route = %route,
        http.response.status_code = Empty,
        graphql.operation.name = Empty,
        graphql.operation.type = Empty,
        user.id = Empty,
        error.type = Empty,
        otel.status_code = Empty,
        client.address = Empty,
    );
    if let Some(sovemu_api::client_ip::ClientIp(Some(ip))) = request.extensions().get() {
        span.record("client.address", tracing::field::display(ip));
    }
    let start = Instant::now();
    let response = next.run(request).instrument(span.clone()).await;
    let status = response.status().as_u16();
    let elapsed = start.elapsed();
    span.record("http.response.status_code", status);
    if response.status().is_server_error() {
        span.record("otel.status_code", "ERROR");
    }
    tracing::debug!(parent: &span, status, elapsed_ms = elapsed.as_millis() as u64, "request");
    sovemu_ops::telemetry::metrics().requests.record(
        elapsed.as_secs_f64(),
        &[
            KeyValue::new("http.request.method", method.to_string()),
            KeyValue::new("http.route", route),
            KeyValue::new("http.response.status_code", i64::from(status)),
        ],
    );
    response
}
