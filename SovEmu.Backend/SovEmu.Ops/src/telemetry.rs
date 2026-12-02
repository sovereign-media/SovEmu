//! Logs, traces and metrics.
//!
//! Logs go to stderr through `tracing`, as text for a person or as JSON lines for a log
//! collector (`SovEmu__Logging__Format`). Every request runs in a `request` span and every game session
//! in a `session` span, so their fields (route, status, session id, game) come with each line
//! logged inside them.
//!
//! With `SovEmu__Telemetry__Otlp__Endpoint` set, the same spans are exported as OpenTelemetry traces and the
//! server's metrics as OpenTelemetry metrics, over OTLP/HTTP to that collector (`/v1/traces`,
//! `/v1/metrics`). The standard `OTEL_*` variables apply on top (`OTEL_SERVICE_NAME`,
//! `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_METRIC_EXPORT_INTERVAL`, …).
//! Unset, nothing is exported and the instruments are no-ops.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::Result;
use crate::error::Context;
use opentelemetry::metrics::{Counter, Histogram, ObservableCounter, ObservableGauge};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry::{KeyValue, global};
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::Ops;
use sovemu_config::LogFormat;

pub const SERVICE: &str = "sovemu-server";

/// How often the library's numbers (accounts, games per system) are counted for the gauges.
const LIBRARY_REFRESH: Duration = Duration::from_secs(60);

/// How one signal's exports have gone, for the admin Telemetry page: kept by [`Recording`]
/// as the SDK's export threads call it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportStatus {
    /// When the last export finished.
    pub last_at: Option<std::time::SystemTime>,
    pub ok: bool,
    /// The last export's error, credentials in URLs masked.
    pub error: Option<String>,
    pub exports: u64,
    pub failures: u64,
}

static TRACES: Mutex<Option<ExportStatus>> = Mutex::new(None);
static METRICS: Mutex<Option<ExportStatus>> = Mutex::new(None);

/// The traces' and the metrics' export status (default before the first export).
pub fn export_status() -> (ExportStatus, ExportStatus) {
    let read = |slot: &Mutex<Option<ExportStatus>>| {
        slot.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
    };
    (read(&TRACES), read(&METRICS))
}

fn record(slot: &Mutex<Option<ExportStatus>>, result: &opentelemetry_sdk::error::OTelSdkResult) {
    let mut status = slot.lock().unwrap_or_else(|e| e.into_inner());
    let status = status.get_or_insert_with(ExportStatus::default);
    status.last_at = Some(std::time::SystemTime::now());
    status.exports += 1;
    match result {
        Ok(()) => {
            status.ok = true;
            status.error = None;
        }
        Err(e) => {
            status.ok = false;
            status.failures += 1;
            status.error = Some(scrub(&e.to_string()));
        }
    }
}

/// An error message with any URL in it redacted: an exporter's error can echo the endpoint,
/// credentials and all.
fn scrub(message: &str) -> String {
    message
        .split(' ')
        .map(|word| {
            let Some(at) = word.find("://") else { return word.to_owned() };
            // The URL, without the punctuation around it (`(http://…)`, `"http://…",`).
            let start = word[..at].rfind(|c: char| !c.is_ascii_alphanumeric()).map_or(0, |i| i + 1);
            let end =
                word[at..].find(['"', '\'', ')', ',', ';', '>']).map_or(word.len(), |i| at + i);
            format!(
                "{}{}{}",
                &word[..start],
                sovemu_config::redact::url(&word[start..end]),
                &word[end..]
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// An exporter that records how each export went ([`export_status`]), then passes the result
/// on.
#[derive(Debug)]
struct Recording<E> {
    inner: E,
    slot: &'static Mutex<Option<ExportStatus>>,
}

impl<E: opentelemetry_sdk::trace::SpanExporter> opentelemetry_sdk::trace::SpanExporter
    for Recording<E>
{
    async fn export(
        &self,
        batch: Vec<opentelemetry_sdk::trace::SpanData>,
    ) -> opentelemetry_sdk::error::OTelSdkResult {
        let result = self.inner.export(batch).await;
        record(self.slot, &result);
        result
    }
    fn shutdown_with_timeout(&self, timeout: Duration) -> opentelemetry_sdk::error::OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }
    fn force_flush(&self) -> opentelemetry_sdk::error::OTelSdkResult {
        self.inner.force_flush()
    }
    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

impl<E: opentelemetry_sdk::metrics::exporter::PushMetricExporter>
    opentelemetry_sdk::metrics::exporter::PushMetricExporter for Recording<E>
{
    async fn export(
        &self,
        metrics: &opentelemetry_sdk::metrics::data::ResourceMetrics,
    ) -> opentelemetry_sdk::error::OTelSdkResult {
        let result = self.inner.export(metrics).await;
        record(self.slot, &result);
        result
    }
    fn force_flush(&self) -> opentelemetry_sdk::error::OTelSdkResult {
        self.inner.force_flush()
    }
    fn shutdown_with_timeout(&self, timeout: Duration) -> opentelemetry_sdk::error::OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }
    fn temporality(&self) -> opentelemetry_sdk::metrics::Temporality {
        self.inner.temporality()
    }
}

/// The exporters, kept to flush and stop them at exit.
#[derive(Default, Debug)]
pub struct Telemetry {
    tracer: Option<SdkTracerProvider>,
    meter: Option<SdkMeterProvider>,
}

impl Telemetry {
    /// Sends what is still buffered. Call outside the async runtime: the exporter's HTTP
    /// client blocks.
    pub fn shutdown(self) {
        if let Some(tracer) = self.tracer
            && let Err(e) = tracer.shutdown()
        {
            eprintln!("telemetry: flushing traces: {e}");
        }
        if let Some(meter) = self.meter
            && let Err(e) = meter.shutdown()
        {
            eprintln!("telemetry: flushing metrics: {e}");
        }
    }
}

/// Installs the log subscriber (stderr, and the admin Logs page's `buffer` when there is one),
/// and the OpenTelemetry exporters when `otel_endpoint` is set.
pub fn init(
    format: LogFormat,
    otel_endpoint: Option<&str>,
    buffer: Option<std::sync::Arc<crate::logs::LogBuffer>>,
) -> Result<Telemetry> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // Timestamps in the server's own time zone (`TZ`; UTC without one), with its offset.
    let local = || tracing_subscriber::fmt::time::ChronoLocal::rfc_3339();
    let logs = match format {
        LogFormat::Text => tracing_subscriber::fmt::layer().with_timer(local()).boxed(),
        LogFormat::Json => tracing_subscriber::fmt::layer()
            .with_timer(local())
            .json()
            .flatten_event(true)
            .with_current_span(true)
            .with_span_list(false)
            .boxed(),
    };
    let mut telemetry = Telemetry::default();
    let traces = match otel_endpoint {
        Some(base) => {
            let base = base.trim_end_matches('/');
            let resource = resource();
            let spans = opentelemetry_otlp::SpanExporter::builder()
                .with_http()
                .with_endpoint(format!("{base}/v1/traces"))
                .build()
                .context("the OTLP trace exporter")?;
            let spans = Recording { inner: spans, slot: &TRACES };
            let tracer = SdkTracerProvider::builder()
                .with_batch_exporter(spans)
                .with_resource(resource.clone())
                .build();
            let metrics = opentelemetry_otlp::MetricExporter::builder()
                .with_http()
                .with_endpoint(format!("{base}/v1/metrics"))
                .build()
                .context("the OTLP metric exporter")?;
            let meter = SdkMeterProvider::builder()
                .with_reader(
                    PeriodicReader::builder(Recording { inner: metrics, slot: &METRICS }).build(),
                )
                .with_resource(resource)
                .build();
            global::set_meter_provider(meter.clone());
            let layer = tracing_opentelemetry::layer().with_tracer(tracer.tracer(SERVICE));
            telemetry = Telemetry { tracer: Some(tracer), meter: Some(meter) };
            Some(layer)
        }
        None => None,
    };
    tracing_subscriber::registry()
        .with(filter)
        .with(logs)
        .with(buffer.map(crate::logs::LogLayer))
        .with(traces)
        .try_init()
        .context("installing the log subscriber")?;
    Ok(telemetry)
}

/// The service's identity: `OTEL_SERVICE_NAME` and `OTEL_RESOURCE_ATTRIBUTES` win.
fn resource() -> Resource {
    let builder = Resource::builder()
        .with_attribute(KeyValue::new("service.version", crate::about::stamp().version()));
    if std::env::var_os("OTEL_SERVICE_NAME").is_some() {
        builder.build()
    } else {
        builder.with_service_name(SERVICE).build()
    }
}

/// The instruments recorded as things happen (the gauges are read by [`observe`]).
#[derive(Debug)]
pub struct Metrics {
    /// `http.server.request.duration`: seconds per API request, by method, route and status.
    pub requests: Histogram<f64>,
    /// `sovemu.sessions.started`: game sessions started, by system.
    pub sessions_started: Counter<u64>,
    /// `sovemu.session.duration`: seconds each game session ran, by system.
    pub session_duration: Histogram<f64>,
    /// `sovemu.sessions.ended`: game sessions ended, by system, core and reason (`crashed`
    /// counts a core that keeps crashing).
    pub sessions_ended: Counter<u64>,
}

/// Session metrics, as `sovemu_sessions` reports sessions starting and ending.
#[derive(Debug)]
pub struct SessionMetrics;

impl sovemu_sessions::Observer for SessionMetrics {
    fn session_started(&self, system: &str) {
        metrics().sessions_started.add(1, &[KeyValue::new("system", system.to_owned())]);
    }

    fn session_ended(&self, ended: &sovemu_sessions::Ended<'_>) {
        metrics()
            .session_duration
            .record(ended.ran.as_secs_f64(), &[KeyValue::new("system", ended.system.to_owned())]);
        metrics().sessions_ended.add(
            1,
            &[
                KeyValue::new("system", ended.system.to_owned()),
                KeyValue::new("core", ended.core.to_owned()),
                KeyValue::new("reason", ended.reason.as_str()),
            ],
        );
    }
}

/// The instruments, made on first use (after [`init`] has installed the exporter, if any).
pub fn metrics() -> &'static Metrics {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    METRICS.get_or_init(|| {
        let meter = global::meter(SERVICE);
        Metrics {
            requests: meter
                .f64_histogram("http.server.request.duration")
                .with_unit("s")
                .with_description("Duration of API requests.")
                .build(),
            sessions_started: meter
                .u64_counter("sovemu.sessions.started")
                .with_description("Game sessions started.")
                .build(),
            session_duration: meter
                .f64_histogram("sovemu.session.duration")
                .with_unit("s")
                .with_description("How long game sessions ran.")
                .with_boundaries(vec![60.0, 300.0, 900.0, 1800.0, 3600.0, 7200.0, 14400.0])
                .build(),
            sessions_ended: meter
                .u64_counter("sovemu.sessions.ended")
                .with_description("Game sessions ended, by why.")
                .build(),
        }
    })
}

/// The gauges, read at each export: sessions running, the sessions the UDP ports allow, accounts
/// and games per system (counted every minute, so an export never waits on the database). Keep
/// the returned value for as long as they should be reported.
#[derive(Debug)]
pub struct Gauges {
    _gauges: Vec<ObservableGauge<u64>>,
    _counters: Vec<ObservableCounter<u64>>,
    _resources: Vec<ObservableGauge<f64>>,
}

pub fn observe(state: &Ops) -> Gauges {
    let meter = global::meter(SERVICE);
    let mut gauges = Vec::new();
    let mut counters = Vec::new();
    let workers = state.workers.clone();
    gauges.push(
        meter
            .u64_observable_gauge("sovemu.sessions")
            .with_description("Game sessions running.")
            .with_callback(move |o| o.observe(workers.count() as u64, &[]))
            .build(),
    );
    let (first, last) = state.config.udp_ports;
    let capacity = u64::from(last - first) + 1;
    gauges.push(
        meter
            .u64_observable_gauge("sovemu.sessions.capacity")
            .with_description("Concurrent game sessions the UDP port range allows.")
            .with_callback(move |o| o.observe(capacity, &[]))
            .build(),
    );
    if let Some(relay) = &state.relay {
        let stats = relay.stats();
        gauges.push(
            meter
                .u64_observable_gauge("sovemu.relay.allocations")
                .with_description("Relayed allocations open on the built-in relay (a relayed player holds one or two).")
                .with_callback(move |o| o.observe(stats.allocations() as u64, &[]))
                .build(),
        );
        let stats = relay.stats();
        counters.push(
            meter
                .u64_observable_counter("sovemu.relay.bytes")
                .with_unit("By")
                .with_description(
                    "Bytes the built-in relay has relayed between players and game sessions.",
                )
                .with_callback(move |o| o.observe(stats.bytes(), &[]))
                .build(),
        );
    }
    let resources = resource_gauges(&meter, state);
    if state.config.otel_endpoint.is_none() {
        // Nothing reads the gauges: no need to count the library.
        return Gauges { _gauges: gauges, _counters: counters, _resources: resources };
    }

    let library: Arc<Mutex<Library>> = Arc::default();
    let counted = library.clone();
    let identity = state.identity.clone();
    tokio::spawn(async move {
        loop {
            match Library::count(&identity).await {
                Ok(now) => *counted.lock().unwrap_or_else(|e| e.into_inner()) = now,
                Err(e) => tracing::warn!(error = %e, "counting the library for metrics"),
            }
            tokio::time::sleep(LIBRARY_REFRESH).await;
        }
    });
    let users = library.clone();
    // Counted when the library changes (`GameCounts`), not by this loop.
    let games = state.catalog.game_counts.clone();
    gauges.push(
        meter
            .u64_observable_gauge("sovemu.users")
            .with_description("Accounts.")
            .with_callback(move |o| {
                o.observe(users.lock().unwrap_or_else(|e| e.into_inner()).users, &[])
            })
            .build(),
    );
    gauges.push(
        meter
            .u64_observable_gauge("sovemu.games")
            .with_description("Games in the library, by system.")
            .with_callback(move |o| {
                for (system, n) in games.get().iter() {
                    o.observe((*n).max(0) as u64, &[KeyValue::new("system", system.clone())]);
                }
            })
            .build(),
    );
    Gauges { _gauges: gauges, _counters: counters, _resources: resources }
}

/// The container's CPU and memory, from the resource sampler's latest reading (`resources`):
/// nothing is observed when the container's counters cannot be read.
fn resource_gauges(
    meter: &opentelemetry::metrics::Meter,
    state: &Ops,
) -> Vec<ObservableGauge<f64>> {
    type Pick = fn(&crate::resources::Usage) -> Option<f64>;
    let gauges: [(&'static str, &'static str, &'static str, Pick); 4] = [
        (
            "sovemu.container.cpu.utilization",
            "1",
            "CPU used by the container (server and game sessions), as a share of the cores it may use.",
            |u| u.cpu_percent.map(|p| p / 100.0),
        ),
        ("sovemu.container.cpu.limit", "{cpu}", "Cores the container may use.", |u| {
            Some(u.allowed_cores)
        }),
        (
            "sovemu.container.memory.usage",
            "By",
            "Memory used by the container, less page cache it can drop.",
            |u| Some(u.memory_used as f64),
        ),
        (
            "sovemu.container.memory.limit",
            "By",
            "The container's memory limit, or the host's memory when it has none.",
            |u| Some(u.memory_limit as f64),
        ),
    ];
    gauges
        .into_iter()
        .map(|(name, unit, description, pick)| {
            let monitor = state.resources.clone();
            meter
                .f64_observable_gauge(name)
                .with_unit(unit)
                .with_description(description)
                .with_callback(move |o| {
                    if let Some(v) = monitor.latest().and_then(|r| r.usage).and_then(|u| pick(&u)) {
                        o.observe(v, &[]);
                    }
                })
                .build()
        })
        .collect()
}

#[derive(Default)]
struct Library {
    users: u64,
}

impl Library {
    async fn count(identity: &sovemu_identity::Identity) -> sovemu_identity::Result<Self> {
        Ok(Self { users: identity.users().await?.len() as u64 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
    use opentelemetry_sdk::trace::{SpanData, SpanExporter};

    /// An exporter whose collector refuses everything, naming itself, credentials and all.
    #[derive(Debug)]
    struct Refused;

    impl SpanExporter for Refused {
        async fn export(&self, _batch: Vec<SpanData>) -> OTelSdkResult {
            Err(OTelSdkError::InternalFailure(
                "sending to (https://user:t0k3n@collector:4318/v1/traces?key=k3y): 401".into(),
            ))
        }
    }

    #[tokio::test]
    async fn exports_are_recorded_with_their_errors_scrubbed() {
        static SLOT: Mutex<Option<ExportStatus>> = Mutex::new(None);
        let exporter = Recording { inner: Refused, slot: &SLOT };
        assert!(exporter.export(Vec::new()).await.is_err(), "the result is passed on");
        let status = SLOT.lock().unwrap().clone().unwrap();
        assert_eq!((status.ok, status.exports, status.failures), (false, 1, 1));
        let error = status.error.unwrap();
        assert!(error.contains("https://***@collector:4318/v1/traces?***"), "{error}");
        assert!(!error.contains("t0k3n") && !error.contains("k3y"), "{error}");
        assert!(error.ends_with(": 401"), "{error}");
        record(&SLOT, &Ok(()));
        let status = SLOT.lock().unwrap().clone().unwrap();
        assert_eq!((status.ok, status.error, status.exports), (true, None, 2));
    }

    #[test]
    fn messages_without_urls_are_left_alone() {
        assert_eq!(scrub("connection refused"), "connection refused");
        assert_eq!(scrub("see \"http://h/p?a=b\","), "see \"http://h/p?***\",");
    }
}
