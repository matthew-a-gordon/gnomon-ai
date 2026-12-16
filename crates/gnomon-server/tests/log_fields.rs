//! The server's events that no conformance run reaches, held to the
//! Telemetry allowlist of ADR-0051 (`support/telemetry.rs`): a connection
//! that fails and the panic hook's line. The startup line is checked in
//! `serve.rs`, which runs the binary, and the worker's panic in
//! `worker_exit.rs`. No test here needs a database.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/telemetry.rs"]
mod telemetry;

use std::time::Duration;

use running::Running;
use telemetry::{Capture, Emitted, Kind};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Waits for the server's event of a failed connection: the one of the
/// listener's that has a field besides its message.
async fn connection_event(telemetry: &Capture) -> Emitted {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let found = telemetry.emitted().into_iter().find(|e| {
            e.kind == Kind::Event && e.target == "gnomon_server::serve" && e.names.len() > 1
        });
        if let Some(event) = found {
            return event;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no event of a failed connection"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The event of a failed connection carries the kind of an IO failure and
/// never the error's text.
#[tokio::test]
async fn a_connection_that_fails_is_logged_within_the_list() {
    let telemetry = Capture::install();
    let server = Running::without_database().await;
    let address = server.base.trim_start_matches("http://");
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(b"not HTTP\r\n\r\n").await.unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;

    let event = connection_event(telemetry).await;
    assert!(event.names.contains(&"error_kind".to_owned()), "{event:?}");
    telemetry.assert_only_allowed("a failed connection");
}

/// The panic hook's event: the panic's file and line, and no message.
#[test]
fn the_panic_log_is_within_the_list() {
    let telemetry = Capture::install();
    gnomon_server::telemetry::log_panic_location();
    let panicked = std::thread::spawn(|| panic!("a test panic")).join();
    // The default hook again, so a failure below prints its message.
    drop(std::panic::take_hook());
    assert!(panicked.is_err());

    let event = telemetry
        .emitted()
        .into_iter()
        .find(|e| e.target == "gnomon_server::telemetry")
        .expect("the panic hook logged");
    for name in ["file", "line"] {
        assert!(event.names.contains(&name.to_owned()), "{event:?}");
    }
    telemetry.assert_only_allowed("the panic hook");
}
