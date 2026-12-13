//! Installs the panic hook of the `gnomon` binary, as `main` does, and
//! panics with the first argument as the message, for
//! `tests/panic_hook.rs`. With `--log` after it, the log starts first, as
//! it does before any command of `gnomon` runs a call.
//!
//! ```text
//! cargo run -p gnomon-server --example panicking -- <message> [--log]
//! ```

use gnomon_server::telemetry;

fn main() {
    telemetry::log_panic_location();
    let mut args = std::env::args().skip(1);
    let message = args.next().unwrap_or_default();
    if args.next().as_deref() == Some("--log") {
        let _telemetry = telemetry::init(None);
    }
    panic!("{message}");
}
