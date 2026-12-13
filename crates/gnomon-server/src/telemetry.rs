//! Logs and traces (#49, stories 48 and 49, ADR-0016, ADR-0017).
//!
//! Logs go to standard error, filtered by `RUST_LOG` (default `info`).
//! gnomon's own events hold no key, no Episode text and no token: an error
//! names its code, and a model error leaves out what the endpoint wrote. A
//! dependency can log what passes through it at `debug` or `trace`, such as
//! the parameters of a database statement, so every target outside gnomon
//! is held at `info`, whatever `RUST_LOG` asks for.
//!
//! Each HTTP request runs in a span named `request` with its operation, so
//! the events of a call, the model usage and cost among them, go together.
//!
//! With the `otlp` feature, `server.otlp` sends the spans and their events
//! to a collector over OTLP/HTTP. Without it, nothing leaves the process,
//! and a configuration that sets `server.otlp` is refused.
//!
//! A panic is logged with its file and line and with no message
//! ([`log_panic_location`]), because a message can hold a stored value or a
//! value from a request.

use gnomon::config::OtlpConfig;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The targets that may log below `info`: gnomon's own crates.
const OWN_TARGETS: [&str; 2] = ["gnomon", "gnomon_server"];

/// What [`init`] set up. [`Telemetry::shutdown`] sends the spans not yet
/// exported.
pub struct Telemetry {
    #[cfg(feature = "otlp")]
    provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
}

impl Telemetry {
    /// Exports what is left, waiting for the collector.
    pub fn shutdown(self) {
        #[cfg(feature = "otlp")]
        if let Some(provider) = self.provider
            && let Err(e) = provider.shutdown()
        {
            eprintln!("gnomon: the last traces were not exported: {e}");
        }
    }
}

/// Replaces the default panic hook, which prints the panic's message to
/// standard error. A message can hold a stored value, such as an Episode's
/// text, and a log must hold none (SECURITY.md, ADR-0030). The new hook logs
/// the panic's file and line at `error` and nothing it carried, or, before
/// [`init`] has run, writes them to standard error. `main` installs it before
/// anything else, so it covers every command, `gnomon mcp` over stdio too.
pub fn log_panic_location() {
    std::panic::set_hook(Box::new(|info| {
        let (file, line) = info
            .location()
            .map_or(("unknown", 0), |at| (at.file(), at.line()));
        if tracing::dispatcher::has_been_set() {
            tracing::error!(file, line, "a thread panicked");
        } else {
            // Before the subscriber exists there is no log to write to.
            eprintln!("gnomon: a thread panicked at {file}:{line}");
        }
    }));
}

/// Installs the process's subscriber: the log on standard error and, when
/// `otlp` is given, OTLP export. Call it once, outside the async runtime.
pub fn init(otlp: Option<&OtlpConfig>) -> Result<Telemetry, String> {
    let requested = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let held = OWN_TARGETS
        .iter()
        .fold(Targets::new().with_default(LevelFilter::INFO), |t, own| {
            t.with_target(*own, LevelFilter::TRACE)
        });
    let log = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
    let registry = tracing_subscriber::registry()
        .with(requested)
        .with(held)
        .with(log);
    match otlp {
        None => {
            registry.init();
            Ok(Telemetry {
                #[cfg(feature = "otlp")]
                provider: None,
            })
        }
        #[cfg(feature = "otlp")]
        Some(config) => {
            use opentelemetry::trace::TracerProvider as _;
            let provider = exporter(config)?;
            let traces = tracing_opentelemetry::layer().with_tracer(provider.tracer("gnomon"));
            registry.with(traces).init();
            Ok(Telemetry {
                provider: Some(provider),
            })
        }
        #[cfg(not(feature = "otlp"))]
        Some(_) => {
            registry.init();
            Err("server.otlp is set, but this binary was built without the otlp feature".into())
        }
    }
}

/// A tracer provider that batches spans and posts them to the collector.
#[cfg(feature = "otlp")]
fn exporter(config: &OtlpConfig) -> Result<opentelemetry_sdk::trace::SdkTracerProvider, String> {
    use opentelemetry_otlp::{Protocol, WithExportConfig};
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(config.traces_url())
        .build()
        .map_err(|e| format!("the OTLP exporter cannot be built: {e}"))?;
    let resource = opentelemetry_sdk::Resource::builder()
        .with_service_name("gnomon")
        .build();
    Ok(opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(resource)
        .build())
}
