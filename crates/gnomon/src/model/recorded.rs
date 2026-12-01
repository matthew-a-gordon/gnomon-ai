//! A [`ModelClient`] for tests, which replays stored replies.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::{ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest};

/// The environment variable that makes [`RecordedClient::open`] record again.
/// Only the value `1` does.
///
/// It starts with `GNOMON_TEST_`, which the configuration's environment
/// overlay leaves alone.
pub const RECORD_FLAG: &str = "GNOMON_TEST_RECORD";

/// A [`ModelClient`] for tests, which replays replies stored in a directory
/// and so needs no key and no network.
///
/// A recording is a JSON file, named by the SHA-256 of the request's role,
/// prompt (its instructions and messages) and schema. A request with no
/// recording panics, so a test that expects a call to fail cannot pass
/// because its recording is missing. The file also holds the request, so a
/// changed prompt shows in review. A request carries no key, so a recording
/// holds none. It does hold the Episode text sent, so record only made-up
/// Episodes.
///
/// # Recording
///
/// Build the client with [`open`](Self::open), whose `live` returns a
/// deployment's [`Models`](super::Models), and use it for both roles:
///
/// ```no_run
/// # use std::sync::Arc;
/// # use gnomon::config::Config;
/// # use gnomon::model::{Models, RecordedClient};
/// let client = Arc::new(RecordedClient::open("tests/recordings/my_test", || {
///     let config = Config::from_file("gnomon.toml").unwrap();
///     Arc::new(Models::from_config(&config.models, |name| std::env::var(name).ok()).unwrap())
/// }));
/// let models = Models::new(client.clone(), client);
/// ```
///
/// Then run the test with
/// [`RECORD_FLAG`] set to `1`, where the variables that hold the models'
/// keys are already set. Do not put a key in the command itself, because the
/// shell's history keeps it:
///
/// ```sh
/// GNOMON_TEST_RECORD=1 cargo nextest run -E 'test(<the test>)'
/// ```
///
/// Each request then goes to the live model, and its reply replaces the
/// stored one. A failure is returned and not stored. A request sent again
/// through the same client gets the reply just stored, as it will when the
/// recording is replayed. For the same reason, give each test its own
/// directory, so two tests that send one request do not replace each other's
/// reply. A recording whose request no test sends any more stays, so delete
/// the directory's files before you record again.
pub struct RecordedClient {
    directory: PathBuf,
    /// The model to record, or `None` to replay.
    live: Option<Arc<dyn ModelClient>>,
    /// The hashes of the requests this client has recorded. Its lock is held while the live
    /// model replies, so recording sends one request at a time.
    recorded: Mutex<HashSet<String>>,
}

/// What a recording's file holds.
#[derive(Serialize, Deserialize)]
struct Recording {
    reply: ModelReply,
    /// For the reviewer. Only the file's name is used to find a recording.
    request: Value,
}

impl RecordedClient {
    /// Replays the recordings in `directory`, or, when [`RECORD_FLAG`] is
    /// set to `1`, records them again from the model `live` returns. `live`
    /// is not called otherwise, so a replay needs no configuration or key.
    pub fn open(
        directory: impl Into<PathBuf>,
        live: impl FnOnce() -> Arc<dyn ModelClient>,
    ) -> RecordedClient {
        if std::env::var_os(RECORD_FLAG).is_some_and(|flag| flag == "1") {
            RecordedClient::record(directory, live())
        } else {
            RecordedClient::replay(directory)
        }
    }

    /// Replays the recordings in `directory`, whatever the flag says.
    pub fn replay(directory: impl Into<PathBuf>) -> RecordedClient {
        RecordedClient {
            directory: directory.into(),
            live: None,
            recorded: Mutex::default(),
        }
    }

    /// Records the replies of `live` in `directory`, whatever the flag says.
    /// It creates the directory when there is none.
    pub fn record(directory: impl Into<PathBuf>, live: Arc<dyn ModelClient>) -> RecordedClient {
        RecordedClient {
            live: Some(live),
            ..RecordedClient::replay(directory)
        }
    }
}

impl ModelClient for RecordedClient {
    /// # Panics
    ///
    /// When it replays and has no recording of `request`, or cannot read or
    /// write one.
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        Box::pin(async move {
            let hash = hash(request);
            let file = self.directory.join(format!("{hash}.json"));
            let Some(live) = &self.live else {
                return Ok(read(&file, request));
            };
            let mut recorded = self.recorded.lock().await;
            if recorded.contains(&hash) {
                return Ok(read(&file, request));
            }
            let reply = live.complete(request).await?;
            write(&file, request, &reply);
            recorded.insert(hash);
            Ok::<_, ModelError>(reply)
        })
    }
}

fn read(file: &Path, request: &ModelRequest) -> ModelReply {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => panic!(
            "there is no recording of this request to the {} role, whose file would be {}. Its \
             role, its prompt or its schema is new or has changed. If that is intended, \
             record it: with a client from RecordedClient::open, run the test with \
             {RECORD_FLAG}=1 and the models' keys, and review the change",
            request.role,
            file.display()
        ),
        Err(e) => panic!("the recording {} cannot be read: {e}", file.display()),
    };
    let recording: Recording = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not a recording: {e}", file.display()));
    recording.reply
}

fn write(file: &Path, request: &ModelRequest, reply: &ModelReply) {
    let recording = Recording {
        reply: reply.clone(),
        request: canonical(request),
    };
    let mut text = serde_json::to_string_pretty(&recording).expect("a recording serialises");
    text.push('\n');
    std::fs::create_dir_all(file.parent().expect("the file is in a directory"))
        .and_then(|()| std::fs::write(file, text))
        .unwrap_or_else(|e| panic!("the recording {} cannot be written: {e}", file.display()));
}

/// The name of a request's recording: the SHA-256 of [`canonical`], in
/// hexadecimal.
fn hash(request: &ModelRequest) -> String {
    Sha256::digest(canonical(request).to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The request's role, prompt and schema, with every object's keys sorted.
/// Another crate in the build can turn on serde_json's `preserve_order`, and
/// a hash must not change with it.
fn canonical(request: &ModelRequest) -> Value {
    sorted(serde_json::to_value(request).expect("a request serialises"))
}

fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            entries.into_iter().map(|(k, v)| (k, sorted(v))).collect()
        }
        Value::Array(items) => items.into_iter().map(sorted).collect(),
        scalar => scalar,
    }
}
