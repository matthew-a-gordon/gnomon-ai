//! The Telemetry allowlist of ADR-0051, defined here once, and a capture in
//! memory of the events, spans and metric attributes gnomon emits, which
//! fails on a name outside the list.
//!
//! [`Capture::install`] sets the process's subscriber and meter provider, so
//! a capture sees what every thread and spawned task emits, a server running
//! in the test process among them. It keeps everything from then on, so a
//! check covers every test that ran before it in the same binary.
//!
//! This module is not part of `support`: a test binary declares it with
//! `#[path]`, and its crate then needs `tracing`, `opentelemetry` with
//! `metrics`, and `opentelemetry_sdk` with `metrics` and `testing`.

#![allow(dead_code)] // Each test binary uses a different part.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use opentelemetry::KeyValue;
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, SdkMeterProvider};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// The names a field of an event or a span may have (ADR-0051). A name that
/// is not here fails the tests: adding one changes the ADR's list too.
pub const FIELDS: &[&str] = &[
    // What ran and how it ended.
    "operation",
    "surface",
    "route",
    "code",
    "sqlstate",
    "outcome",
    // Durations, counts, token counts and cost. A count of something new
    // takes a name here.
    "duration",
    "deadline",
    "calls",
    "value_length",
    "input_tokens",
    "output_tokens",
    "cost_usd",
    // The model and the build.
    "model",
    "build_version",
    "instance_id",
    // The Tenant, and the IDs gnomon generates.
    "tenant",
    "episode",
    "node",
    "edge",
    "version",
    "stage_record",
    // The server's own events: the kind of a failed connection or accept,
    // where a panic was, and which components the startup line started.
    "error_kind",
    "file",
    "line",
    "api",
    "mcp",
    "worker",
    // The fields of gnomon's own events (#517).
    "stage",
    "bound",
    "precision",
    "reason",
    "message",
];

/// The names a metric attribute may have: no ID, since each one is a new
/// series.
pub const METRIC_LABELS: &[&str] = &[
    "operation",
    "surface",
    "outcome",
    "code",
    "stage",
    "model",
    "tenant",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Event,
    Span,
    Metric,
}

/// One thing gnomon emitted: the names of its fields or attributes, never
/// their values.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Emitted {
    pub kind: Kind,
    /// The target of an event or a span, or the name of a metric.
    pub target: String,
    pub names: Vec<String>,
}

impl Emitted {
    pub fn new<S: Into<String>>(
        kind: Kind,
        target: &str,
        names: impl IntoIterator<Item = S>,
    ) -> Emitted {
        Emitted {
            kind,
            target: target.to_owned(),
            names: names.into_iter().map(Into::into).collect(),
        }
    }
}

/// Whether an event or a span is gnomon's, by its target or by the module
/// that emits it: the driver, the HTTP stack and the container library log
/// through tracing too.
pub fn is_gnomons(target: &str, module_path: Option<&str>) -> bool {
    target.starts_with("gnomon") || module_path.is_some_and(|m| m.starts_with("gnomon"))
}

/// The events and spans, as the subscriber that collects them. A clone
/// collects into the same place.
#[derive(Clone, Default)]
pub struct Traces {
    emitted: Arc<Mutex<BTreeSet<Emitted>>>,
    spans: Arc<AtomicU64>,
}

impl Traces {
    fn keep(&self, kind: Kind, metadata: &Metadata<'_>) {
        // Every name the callsite declares, those a span records later and
        // those with no value this time among them.
        let names = metadata.fields().iter().map(|f| f.name());
        let emitted = Emitted::new(kind, metadata.target(), names);
        self.emitted.lock().unwrap().insert(emitted);
    }
}

impl Subscriber for Traces {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        is_gnomons(metadata.target(), metadata.module_path())
    }
    fn new_span(&self, span: &Attributes<'_>) -> Id {
        self.keep(Kind::Span, span.metadata());
        Id::from_u64(1 + self.spans.fetch_add(1, Ordering::Relaxed))
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        self.keep(Kind::Event, event.metadata());
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

/// Events, spans and metrics, held in memory.
pub struct Capture {
    traces: Traces,
    meters: SdkMeterProvider,
    metrics: InMemoryMetricExporter,
}

impl Capture {
    /// A capture that sees only what is sent to it: its
    /// [`subscriber`](Self::subscriber) and its [`meters`](Self::meters).
    pub fn new() -> Capture {
        let metrics = InMemoryMetricExporter::default();
        Capture {
            traces: Traces::default(),
            meters: SdkMeterProvider::builder()
                .with_periodic_exporter(metrics.clone())
                .build(),
            metrics,
        }
    }

    /// The process's capture, installed on the first call. Call it before
    /// anything emits, and before anything creates a metric instrument.
    pub fn install() -> &'static Capture {
        static INSTALLED: OnceLock<Capture> = OnceLock::new();
        INSTALLED.get_or_init(|| {
            let capture = Capture::new();
            tracing::subscriber::set_global_default(capture.subscriber())
                .expect("no other subscriber is set for the process");
            opentelemetry::global::set_meter_provider(capture.meters.clone());
            capture
        })
    }

    pub fn subscriber(&self) -> Traces {
        self.traces.clone()
    }

    pub fn meters(&self) -> &SdkMeterProvider {
        &self.meters
    }

    /// Everything captured so far.
    pub fn emitted(&self) -> BTreeSet<Emitted> {
        self.meters.force_flush().unwrap();
        let mut emitted = self.traces.emitted.lock().unwrap().clone();
        for resource in self.metrics.get_finished_metrics().unwrap() {
            for scope in resource.scope_metrics() {
                for metric in scope.metrics() {
                    for point in attributes(metric.data()) {
                        // The meter's own attributes label its series too.
                        let names = scope.scope().attributes().chain(point);
                        let names = names.map(|a| a.key.as_str().to_owned());
                        emitted.insert(Emitted::new(Kind::Metric, metric.name(), names));
                    }
                }
            }
        }
        emitted
    }

    /// Fails when anything captured has a name outside the list. `context`
    /// says what ran before the check, such as a case's file. Under `cargo
    /// test` the installed capture also holds what the tests running beside
    /// it emitted, so the failure's target says where the name came from.
    pub fn assert_only_allowed(&self, context: &str) {
        let mut outside = Vec::new();
        for e in self.emitted() {
            let (what, of, allowed) = match e.kind {
                Kind::Event => ("event of", "field", FIELDS),
                Kind::Span => ("span of", "field", FIELDS),
                Kind::Metric => ("metric", "attribute", METRIC_LABELS),
            };
            for name in &e.names {
                if !allowed.contains(&name.as_str()) {
                    outside.push(format!("{what} {}: {of} `{name}`", e.target));
                }
            }
        }
        assert!(
            outside.is_empty(),
            "{context}: gnomon emitted what ADR-0051's list does not name: {outside:#?}"
        );
    }
}

/// The attributes of each data point of a metric.
fn attributes(data: &AggregatedMetrics) -> Vec<Vec<&KeyValue>> {
    fn of<T>(data: &MetricData<T>) -> Vec<Vec<&KeyValue>> {
        match data {
            MetricData::Gauge(g) => g.data_points().map(|p| p.attributes().collect()).collect(),
            MetricData::Sum(s) => s.data_points().map(|p| p.attributes().collect()).collect(),
            MetricData::Histogram(h) => h.data_points().map(|p| p.attributes().collect()).collect(),
            MetricData::ExponentialHistogram(h) => {
                h.data_points().map(|p| p.attributes().collect()).collect()
            }
        }
    }
    match data {
        AggregatedMetrics::F64(d) => of(d),
        AggregatedMetrics::U64(d) => of(d),
        AggregatedMetrics::I64(d) => of(d),
    }
}
