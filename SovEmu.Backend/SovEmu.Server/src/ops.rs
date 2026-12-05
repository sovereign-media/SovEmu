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

/// How long `--health-check` waits for the server, in all: under Compose's 5 s timeout.
const CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

/// `sovemu-server --health-check`: one `GET /health` to the server listening on `listen` (on
/// loopback when it listens on every address), which must answer 200 and `ok`.
pub(crate) fn check_health(listen: std::net::SocketAddr) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};

    use anyhow::{Context, bail};

    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    let addr = SocketAddr::new(ip, listen.port());
    let mut stream = TcpStream::connect_timeout(&addr, CHECK_TIMEOUT)
        .with_context(|| format!("connecting to {addr}"))?;
    stream.set_read_timeout(Some(CHECK_TIMEOUT))?;
    stream.set_write_timeout(Some(CHECK_TIMEOUT))?;
    stream.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut answer = Vec::new();
    // At most a few KiB: anything longer is not the health route's answer.
    stream.take(16 * 1024).read_to_end(&mut answer).context("reading the answer")?;
    let answer = String::from_utf8_lossy(&answer);
    let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
    let status = head.lines().next().unwrap_or_default();
    if status.split_whitespace().nth(1) != Some("200") || !body.starts_with("ok") {
        bail!("{addr} answered {status:?}: {:?}", body.trim());
    }
    println!("ok");
    Ok(())
}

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
        // HTTPS only, from now on, for whichever host this came from over HTTPS. Browsers ignore
        // it over plain HTTP (RFC 6797, 8.1), so a LAN address keeps working; a reverse proxy's
        // own header is kept.
        ("strict-transport-security", "max-age=15552000"),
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

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener};

    use super::check_health;

    /// A server on a free loopback port that reads one request and gives `answer`; returns the
    /// address it listens on, as `0.0.0.0` so the check has to pick loopback itself.
    fn answering(answer: &'static str) -> (SocketAddr, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let n = stream.read(&mut request).unwrap();
            stream.write_all(answer.as_bytes()).unwrap();
            String::from_utf8_lossy(&request[..n]).into_owned()
        });
        (SocketAddr::from(([0, 0, 0, 0], port)), server)
    }

    #[test]
    fn a_server_that_answers_ok_is_healthy() {
        let (addr, server) = answering("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok");
        check_health(addr).unwrap();
        assert!(server.join().unwrap().starts_with("GET /health HTTP/1.0\r\n"));
    }

    #[test]
    fn an_unavailable_database_is_unhealthy() {
        let (addr, server) =
            answering("HTTP/1.1 503 Service Unavailable\r\n\r\ndatabase unavailable");
        let err = check_health(addr).unwrap_err().to_string();
        assert!(err.contains("503") && err.contains("database unavailable"), "{err}");
        server.join().unwrap();
    }

    #[test]
    fn no_server_is_unhealthy() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        assert!(check_health(free).is_err());
    }
}
