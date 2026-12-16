//! The HTTP client the chat adapters share.

use std::error::Error as _;
use std::time::{Duration, SystemTime};

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue, InvalidHeaderValue, RETRY_AFTER};
use serde_json::{Value, json};

use super::{ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, deadline};
use crate::config::ConfigError;

/// How long opening a connection may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a request of [`client_builder`]'s client may take, from
/// connecting to the end of the response, unless the request sets its own.
/// Every attempt of an [`Http`] does.
const TIMEOUT: Duration = Duration::from_secs(600);

/// The most bytes read of a chat or rerank response: 4 MiB. The embedder
/// computes its own cap from its batch.
pub(crate) const RESPONSE_CAP: usize = 4 * 1024 * 1024;

/// The codes of a 429 that reports a spend or quota cap, which no retry
/// fixes. They are OpenAI's, and `insufficient_quota` is also what its
/// compatible servers send.
const CAPS: [&str; 6] = [
    "insufficient_quota",
    "credit_balance_exhausted",
    "organization_spend_limit_exceeded",
    "project_spend_limit_exceeded",
    "api_key_spend_limit_exceeded",
    "organization_usage_limit_exceeded",
];

/// The cap that `status` and `code` report, when they report one.
pub(crate) fn spend_cap(status: u16, code: Option<&str>) -> Option<&str> {
    code.filter(|code| status == 429 && CAPS.contains(code))
}

/// Whether a call that a vendor answered with `status` and `code` can succeed
/// if it is sent again: after a 429 that reports no spend or quota cap, or a
/// 5xx.
pub(crate) fn is_transient_status(status: u16, code: Option<&str>) -> bool {
    (status == 429 && spend_cap(status, code).is_none()) || (500..600).contains(&status)
}

/// What an adapter reports when a success is larger than its cap.
pub(crate) const TOO_LARGE: &str = "it is larger than the size limit";

/// Why a call to an embeddings or rerank endpoint failed. The caller keeps
/// what it stored before and tries again later. An error leaves out what the
/// endpoint wrote, because it can repeat the texts or the key that was sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HttpError {
    /// The request did not reach the endpoint, or its response did not come
    /// back whole.
    #[error("the endpoint could not be reached: {reason}")]
    Network {
        /// What failed. It holds no key and nothing the request or the response
        /// carried.
        reason: String,
    },
    /// The endpoint answered with an HTTP status that is not a success.
    #[error("the endpoint answered with status {status}{}", code.as_ref().map_or_else(String::new, |c| format!(" ({c})")))]
    Status {
        /// The HTTP status.
        status: u16,
        /// The vendor's name for the error, when it gave one that is an
        /// identifier.
        code: Option<String>,
        /// How long the endpoint asked to be left alone, in its
        /// `Retry-After` header.
        retry_after: Option<Duration>,
    },
    /// The endpoint answered with a success whose body is not its API's
    /// response.
    #[error("the endpoint's response cannot be read: {0}")]
    UnexpectedResponse(&'static str),
}

impl HttpError {
    /// Whether the same call can succeed if it is sent again: after a
    /// network error, a 429 that reports no spend or quota cap, or a 5xx.
    pub fn is_transient(&self) -> bool {
        match self {
            HttpError::Network { .. } => true,
            HttpError::Status { status, code, .. } => is_transient_status(*status, code.as_deref()),
            HttpError::UnexpectedResponse(_) => false,
        }
    }

    /// How long the endpoint asked to be left alone before the next call.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            HttpError::Status { retry_after, .. } => *retry_after,
            HttpError::Network { .. } | HttpError::UnexpectedResponse(_) => None,
        }
    }

    /// The error, with what the response's `Retry-After` header asked.
    pub(crate) fn asking_to_wait(mut self, asked: Option<Duration>) -> HttpError {
        if let HttpError::Status { retry_after, .. } = &mut self {
            *retry_after = asked;
        }
        self
    }
}

/// A request to a vendor, which is always a POST of JSON.
pub(crate) struct HttpRequest {
    pub url: String,
    pub headers: Vec<(&'static str, HeaderValue)>,
    pub body: Value,
}

/// One vendor's chat API: how a request is written and a response is read.
pub(super) trait ChatApi: Send + Sync {
    fn request(&self, request: &ModelRequest) -> HttpRequest;

    /// Reads the response to `request`. `body` is null when it is not JSON,
    /// as a proxy's error page is not.
    fn parse(
        &self,
        request: &ModelRequest,
        status: u16,
        body: &Value,
    ) -> Result<ModelReply, ModelError>;
}

/// A [`ModelClient`] that calls a [`ChatApi`] over HTTP.
pub(super) struct HttpModelClient<A> {
    pub api: A,
    pub http: Http,
}

/// The HTTP client of the adapters, and how long one attempt may take.
#[derive(Debug, Clone)]
pub(crate) struct Http {
    client: reqwest::Client,
    timeout: Duration,
}

impl Http {
    pub(crate) fn new(client: reqwest::Client, timeout: Duration) -> Http {
        Http { client, timeout }
    }

    /// One attempt at `request`. It ends after the timeout, from connecting
    /// to the end of the response, or when its stage does if that is sooner
    /// ([`deadline`]).
    pub(crate) fn post(&self, request: HttpRequest) -> reqwest::RequestBuilder {
        let HttpRequest { url, headers, body } = request;
        let mut post = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .timeout(deadline::clip(self.timeout));
        for (name, value) in headers {
            post = post.header(name, value);
        }
        post
    }
}

/// An HTTP client for the adapters, whose attempts end after `timeout`. It
/// opens no connection.
pub(crate) fn client(timeout: Duration) -> Result<Http, ConfigError> {
    client_builder()?
        .build()
        .map(|client| Http::new(client, timeout))
        .map_err(|_| ConfigError::new("the HTTP client cannot be built"))
}

pub(crate) fn client_builder() -> Result<reqwest::ClientBuilder, ConfigError> {
    // reqwest's own config would take the process's default provider, which
    // can be another than aws-lc-rs (ADR-0021).
    let tls = crate::connect::http_tls_config()
        .map_err(|e| ConfigError::new(format_args!("TLS: {e}")))?;
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        // reqwest removes `authorization` before it follows a redirect to
        // another host, but not a header such as `x-api-key`.
        .redirect(reqwest::redirect::Policy::none())
        // Only the attempt budget sends a request again.
        .retry(reqwest::retry::never())
        // Closing idle connections would take a background task (ADR-0016).
        .pool_idle_timeout(None)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TIMEOUT))
}

impl<A: ChatApi> ModelClient for HttpModelClient<A> {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        Box::pin(async move {
            let post = self.http.post(self.api.request(request));
            let response = post.send().await.map_err(network)?;
            let status = response.status().as_u16();
            let asked = retry_after(response.headers());
            let body = json_body(response, RESPONSE_CAP)
                .await
                .map_err(network)?
                .ok_or(ModelError::UnexpectedResponse(TOO_LARGE))?;
            let mut reply = self.api.parse(request, status, &body);
            if let Err(ModelError::Status { retry_after, .. }) = &mut reply {
                *retry_after = asked;
            }
            reply
        })
    }
}

/// The body of `response` as JSON, read as it arrives and no further than
/// `cap` bytes. It is null when it is not JSON.
///
/// A success over the cap is `None`. Any other status over the cap is null, as
/// a body that is not JSON is, so that the status still decides the error and
/// a 429 or a 5xx is still retried.
pub(crate) async fn json_body(
    mut response: reqwest::Response,
    cap: usize,
) -> Result<Option<Value>, reqwest::Error> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > cap - body.len() {
            return Ok((!response.status().is_success()).then_some(Value::Null));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(serde_json::from_slice(&body).unwrap_or_default()))
}

/// How long a response asks to be left alone, in its `Retry-After` header:
/// seconds, or the HTTP date to wait for.
pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        // Seconds too many for a u64 are more than any call waits.
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    let until = httpdate::parse_http_date(value).ok()?;
    // A date that has passed asks for no wait.
    Some(until.duration_since(SystemTime::now()).unwrap_or_default())
}

/// A header value that holds a key. Its `Debug` does not show it.
pub(crate) fn secret(value: &str) -> Result<HeaderValue, InvalidHeaderValue> {
    let mut value = HeaderValue::from_str(value)?;
    value.set_sensitive(true);
    Ok(value)
}

/// The request's messages, in the shape both APIs take.
pub(super) fn messages(request: &ModelRequest) -> impl Iterator<Item = Value> {
    request
        .messages
        .iter()
        .map(|message| json!({"role": message.author, "content": message.text}))
}

/// A failed exchange, with each cause in turn, such as a refused certificate.
/// The URL is left out.
pub(crate) fn network_reason(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut reason = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        reason.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    reason
}

fn network(error: reqwest::Error) -> ModelError {
    ModelError::Network {
        reason: network_reason(error),
    }
}

/// The error for a vendor's `status`, with the first of `codes` that is an
/// identifier as a stage record takes one
/// ([`StageError::code`](crate::StageError::code)). Any other text could
/// repeat what was sent.
pub(super) fn status_error<'a>(
    status: u16,
    codes: impl IntoIterator<Item = &'a Value>,
) -> ModelError {
    ModelError::Status {
        status,
        code: status_code(codes),
        retry_after: None,
    }
}

/// The first of `codes` that names a spend or quota cap, or else the first
/// that is an identifier as a stage record takes one.
pub(crate) fn status_code<'a>(codes: impl IntoIterator<Item = &'a Value>) -> Option<String> {
    let is_identifier = |code: &&str| {
        code.len() <= 63
            && code.starts_with(|c: char| c.is_ascii_lowercase())
            && code
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.'))
    };
    let codes: Vec<&str> = codes
        .into_iter()
        .filter_map(Value::as_str)
        .filter(is_identifier)
        .collect();
    codes
        .iter()
        .find(|code| CAPS.contains(code))
        .or(codes.first())
        .map(|code| (*code).to_owned())
}

#[cfg(test)]
pub(super) mod testing {
    use reqwest::header::HeaderValue;
    use serde_json::{Value, json};

    use crate::model::{Author, Message, ModelRequest, ModelRole};

    pub fn header(value: &str) -> HeaderValue {
        HeaderValue::from_str(value).unwrap()
    }

    /// A Kind's schema with every bound of the profile, optional properties
    /// at three levels, and a property with a keyword's name.
    pub fn kind_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1, "maxLength": 80},
                "age": {"type": "integer", "minimum": 0, "exclusiveMaximum": 150},
                "minimum": {"type": "number", "maximum": 5, "exclusiveMinimum": 0},
                "homes": {"type": "array", "minItems": 2, "maxItems": 9, "items": {
                    "type": "object",
                    "properties": {
                        "city": {"type": "string"},
                        "until": {"type": "string", "format": "date"}
                    },
                    "required": ["city"]
                }},
                "ended": {"anyOf": [
                    {"type": "boolean"},
                    {
                        "type": "object",
                        "properties": {"why": {"type": "string", "enum": ["moved"]}}
                    }
                ]}
            },
            "required": ["name"]
        })
    }

    /// A schema with keywords beside its `anyOf`, which Anthropic's
    /// structured output refuses. Without its description, the Store accepts
    /// it as the schema of a Kind's property, but not as a whole Kind's.
    pub fn schema_beside_any_of() -> Value {
        json!({
            "type": "object",
            "description": "A place.",
            "properties": {"a": {"type": "string"}, "note": {"type": "string"}},
            "required": ["a"],
            "anyOf": [
                {
                    "properties": {"a": {"type": "string", "enum": ["x"]}, "b": {"type": "integer"}},
                    "required": ["b"]
                },
                {"required": ["note"]}
            ]
        })
    }

    /// Schemas for a reply whose required `home` has a property named both
    /// beside an `anyOf` and inside it, each with a reply that satisfies it.
    pub fn both_sides_of_an_any_of() -> Vec<(Value, Value)> {
        let address = json!({
            "type": "object",
            "properties": {"city": {"type": "string"}, "zip": {"type": "string"}},
            "required": ["city", "zip"]
        });
        let in_oslo = json!({"properties": {"city": {"const": "Oslo"}}});
        let zip = json!({"properties": {"zip": {"type": "string"}}, "required": ["zip"]});
        let oslo = json!({"city": "Oslo", "zip": "1"});
        let home = |beside: &Value, inside: &Value| {
            json!({
                "type": "object",
                "properties": {"address": beside},
                "required": ["address"],
                "anyOf": [{"properties": {"address": inside}}]
            })
        };
        let list = |items: &Value| json!({"type": "array", "items": items});
        let cases = [
            (home(&address, &in_oslo), json!({"address": oslo})),
            (
                home(&list(&address), &list(&in_oslo)),
                json!({"address": [oslo]}),
            ),
            (
                home(
                    &json!({"anyOf": [zip]}),
                    &json!({"anyOf": [in_oslo, {"type": "null"}]}),
                ),
                json!({"address": oslo}),
            ),
            // The properties of both are named only by the elements of a list.
            (
                home(
                    &json!({"anyOf": [list(&address)]}),
                    &json!({"anyOf": [list(&in_oslo), {"type": "null"}]}),
                ),
                json!({"address": [oslo]}),
            ),
        ];
        let schema =
            |home| json!({"type": "object", "properties": {"home": home}, "required": ["home"]});
        cases
            .map(|(home, value)| (schema(home), json!({"home": value})))
            .into()
    }

    /// A schema for a reply whose `item` has a `code`, with its type beside an
    /// `anyOf` and its bound inside it.
    pub fn code_schema() -> Value {
        json!({"type": "object", "properties": {"item": {
            "type": "object",
            "properties": {"code": {"type": "string"}},
            "required": ["code"],
            "anyOf": [{"properties": {"code": {"maxLength": 3}}}]
        }}, "required": ["item"]})
    }

    pub fn request(schema: Value) -> ModelRequest {
        ModelRequest {
            role: ModelRole::Main,
            instructions: "Describe the Node.".into(),
            messages: vec![Message {
                author: Author::User,
                text: "Ada joined Acme.".into(),
            }],
            schema,
        }
    }
}

// Two attributes, because cargo-mutants skips `cfg(test)` code only when the
// attribute names `test` alone.
#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::net::SocketAddr;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;
    use tokio::time::Instant;

    use reqwest::header::{HeaderMap, RETRY_AFTER};

    use super::testing::{header, kind_schema, request};
    use super::{Http, HttpModelClient, client_builder, retry_after};
    use crate::config::{BaseUrl, ChatAdapter, ChatModelConfig, Config};
    use crate::model::anthropic::Anthropic;
    use crate::model::deadline;
    use crate::model::{
        Call, ChatRequest, ModelClient, ModelError, ModelRequest, ModelRole, Models, RecordedClient,
    };

    /// A vendor on a Unix socket, which is no network. To each request it
    /// writes one response and closes the connection.
    struct Vendor {
        directory: tempfile::TempDir,
        seen: Arc<Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
    }

    /// A directory for a Unix socket. It is under `/tmp` whatever `TMPDIR`
    /// says, because Linux refuses a socket path of 108 bytes or more.
    fn socket_directory() -> tempfile::TempDir {
        tempfile::tempdir_in("/tmp").unwrap()
    }

    impl Vendor {
        fn start(response: String) -> Vendor {
            let directory = socket_directory();
            let listener = UnixListener::bind(directory.path().join("vendor")).unwrap();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let task = tokio::spawn({
                let seen = seen.clone();
                async move {
                    loop {
                        let (mut stream, _) = listener.accept().await.unwrap();
                        let mut sent = String::new();
                        while !whole(&sent) {
                            let mut buffer = [0; 4096];
                            let read = stream.read(&mut buffer).await.unwrap();
                            assert_ne!(read, 0, "the request was cut short: {sent}");
                            sent.push_str(std::str::from_utf8(&buffer[..read]).unwrap());
                        }
                        seen.lock().unwrap().push(sent);
                        stream.write_all(response.as_bytes()).await.unwrap();
                    }
                }
            });
            Vendor {
                directory,
                seen,
                task,
            }
        }

        /// The adapters' own HTTP client, connected to this vendor.
        fn http(&self) -> Http {
            http(&self.directory.path().join("vendor"))
        }

        /// Each request the vendor was sent.
        fn seen(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for Vendor {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn http(socket: &Path) -> Http {
        let client = client_builder()
            .unwrap()
            .unix_socket(socket)
            .build()
            .unwrap();
        Http::new(client, Duration::from_secs(60))
    }

    /// A success whose JSON `body` is whole.
    fn success(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// Sends one request to a vendor that answers `response`. Returns what
    /// the client made of it, and each request the vendor was sent.
    async fn exchange(response: String) -> (Result<String, ModelError>, Vec<String>) {
        let vendor = Vendor::start(response);
        let reply = client(vendor.http())
            .complete(&request(kind_schema()))
            .await;
        (reply.map(|reply| reply.text), vendor.seen())
    }

    /// Whether `sent` holds the whole body its `content-length` gives.
    fn whole(sent: &str) -> bool {
        let Some((head, body)) = sent.split_once("\r\n\r\n") else {
            return false;
        };
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .expect("the request has a content-length");
        body.len() >= length.parse().unwrap()
    }

    fn client(http: Http) -> HttpModelClient<Anthropic> {
        let config = ChatModelConfig {
            adapter: ChatAdapter::Anthropic,
            base_url: BaseUrl::try_from("http://vendor.example".to_owned()).unwrap(),
            model: "claude-opus-5-5".into(),
            api_key_env: None,
        };
        HttpModelClient {
            api: Anthropic::new(&config, Some("sk-secret")).unwrap(),
            http,
        }
    }

    #[test]
    fn a_retry_after_is_read_as_seconds_or_a_date_and_anything_else_is_ignored() {
        let asked = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, header(value));
            retry_after(&headers)
        };
        assert_eq!(asked("0"), Some(Duration::ZERO));
        assert_eq!(asked(" 120 "), Some(Duration::from_secs(120)));
        assert_eq!(
            asked("99999999999999999999"),
            Some(Duration::from_secs(u64::MAX))
        );
        // A date in the past, in each of the three forms HTTP has had.
        for date in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(asked(date), Some(Duration::ZERO), "{date}");
        }
        for unread in ["", "-1", "1.5", "soon"] {
            assert_eq!(asked(unread), None, "{unread:?}");
        }
        assert_eq!(retry_after(&HeaderMap::new()), None);
    }

    #[tokio::test]
    async fn a_request_is_posted_as_json_with_its_key_and_its_response_is_parsed() {
        let body = r#"{"content":[{"type":"text","text":"{}"}],"stop_reason":"end_turn"}"#;
        let (reply, seen) = exchange(success(body)).await;

        assert_eq!(reply, Ok("{}".to_owned()));
        assert_eq!(seen.len(), 1);
        for line in [
            "POST /v1/messages HTTP/1.1\r\n",
            "\r\ncontent-type: application/json\r\n",
            "\r\nx-api-key: sk-secret\r\n",
        ] {
            assert!(seen[0].contains(line), "{line:?} is not in: {}", seen[0]);
        }
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed_so_the_key_goes_nowhere_else() {
        let (reply, seen) = exchange(
            "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://other.example/\r\n\
             content-length: 0\r\nconnection: close\r\n\r\n"
                .to_owned(),
        )
        .await;

        let code = None;
        let retry_after = None;
        assert_eq!(
            reply,
            Err(ModelError::Status {
                status: 307,
                code,
                retry_after
            })
        );
        assert_eq!(seen.len(), 1);
    }

    #[tokio::test]
    async fn a_connection_that_fails_or_is_lost_is_a_network_error_that_names_no_url() {
        let (lost, _) = exchange(
            "HTTP/1.1 200 OK\r\ncontent-length: 99\r\nconnection: close\r\n\r\n{".to_owned(),
        )
        .await;
        let directory = socket_directory();
        let nobody = directory.path().join("none");
        // A path too long to be a socket address would fail the request too.
        SocketAddr::from_pathname(&nobody).unwrap();
        let unreachable = client(http(&nobody))
            .complete(&request(kind_schema()))
            .await
            .map(|reply| reply.text);

        for reply in [lost, unreachable] {
            let Err(ModelError::Network { reason }) = &reply else {
                panic!("not a network error: {reply:?}");
            };
            assert!(!reason.contains("vendor.example"), "{reason}");
            assert!(!reason.contains("sk-secret"), "{reason}");
        }
    }

    #[tokio::test]
    async fn in_a_stage_an_attempt_ends_when_the_stage_has_no_time_left() {
        let directory = socket_directory();
        // A connection waits to be accepted, so no request is ever answered.
        let _silent = UnixListener::bind(directory.path().join("vendor")).unwrap();
        let client = client(http(&directory.path().join("vendor")));
        let request = request(kind_schema());
        let started = Instant::now();

        let ends = Some(started + Duration::from_millis(300));
        let attempt = deadline::ending(ends, client.complete(&request));
        let reply = tokio::time::timeout(Duration::from_secs(30), attempt)
            .await
            .expect("the attempt ended");

        assert!(
            matches!(reply, Err(ModelError::Network { .. })),
            "{reply:?}"
        );
        // The configured timeout is 60 seconds.
        let took = started.elapsed();
        assert!(
            (Duration::from_millis(300)..Duration::from_secs(15)).contains(&took),
            "{took:?}"
        );
    }

    /// A main role on Anthropic's API and a small role on OpenAI's, each with
    /// its own key, with the Sentence moved from the small role to the main.
    fn models(vendor: &Vendor) -> Models {
        let config = Config::from_value(
            json!({"models": {
                "main": {
                    "adapter": "anthropic",
                    "base_url": "http://main.example",
                    "model": "main-model",
                    "api_key_env": "MAIN_KEY"
                },
                "small": {
                    "adapter": "openai",
                    "base_url": "http://small.example/v1",
                    "model": "small-model",
                    "api_key_env": "SMALL_KEY"
                },
                "calls": {"sentence": "main"}
            }}),
            [],
        )
        .unwrap();
        // The key files some hosts mount end with a newline.
        let key = |name: &str| Some(format!("the-{name}\n"));
        Models::with_http(&config.models, key, vendor.http()).unwrap()
    }

    /// A response that both APIs read as the reply `{}`.
    fn either_api() -> String {
        success(
            &json!({
                "content": [{"type": "text", "text": "{}"}],
                "stop_reason": "end_turn",
                "choices": [{"message": {"content": "{}"}, "finish_reason": "stop"}]
            })
            .to_string(),
        )
    }

    const TO_MAIN: [&str; 4] = [
        "POST /v1/messages HTTP/1.1\r\n",
        "\r\nhost: main.example\r\n",
        "\r\nx-api-key: the-MAIN_KEY\r\n",
        "\"model\":\"main-model\"",
    ];
    const TO_SMALL: [&str; 4] = [
        "POST /v1/chat/completions HTTP/1.1\r\n",
        "\r\nhost: small.example\r\n",
        "\r\nauthorization: Bearer the-SMALL_KEY\r\n",
        "\"model\":\"small-model\"",
    ];

    #[track_caller]
    fn assert_holds(sent: &str, parts: [&str; 4]) {
        for part in parts {
            assert!(sent.contains(part), "{part:?} is not in: {sent}");
        }
    }

    #[tokio::test]
    async fn a_configured_call_reaches_its_role_with_that_roles_adapter_model_and_key() {
        let vendor = Vendor::start(either_api());
        let models = models(&vendor);

        for call in [Call::MentionExtraction, Call::NodeSummary, Call::Sentence] {
            let request = ChatRequest::new("", "", json!({"type": "object"}));
            let _: Value = models.call(call, request).await.unwrap();
        }

        let seen = vendor.seen();
        assert_eq!(seen.len(), 3);
        assert_holds(&seen[0], TO_MAIN);
        assert_holds(&seen[1], TO_SMALL);
        // The configuration moved this call.
        assert_holds(&seen[2], TO_MAIN);
    }

    #[tokio::test]
    async fn the_configured_models_can_be_recorded_for_both_roles_with_no_key_stored() {
        let vendor = Vendor::start(either_api());
        let directory = tempfile::tempdir().unwrap();
        let recorder = RecordedClient::record(directory.path(), Arc::new(models(&vendor)));
        let requests = [ModelRole::Main, ModelRole::Small].map(|role| ModelRequest {
            role,
            ..request(kind_schema())
        });

        for request in &requests {
            recorder.complete(request).await.unwrap();
        }

        let seen = vendor.seen();
        assert_eq!(seen.len(), 2);
        assert_holds(&seen[0], TO_MAIN);
        assert_holds(&seen[1], TO_SMALL);
        let replay = RecordedClient::replay(directory.path());
        for request in &requests {
            assert_eq!(replay.complete(request).await.unwrap().text, "{}");
        }
        let mut files = 0;
        for file in std::fs::read_dir(directory.path()).unwrap() {
            let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
            assert!(!text.contains("_KEY"), "{text}");
            files += 1;
        }
        assert_eq!(files, 2);
    }
}
