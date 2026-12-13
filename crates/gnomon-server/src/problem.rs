//! Errors as RFC 9457 problem details.
//!
//! Every error the server returns is a JSON object of media type
//! `application/problem+json`:
//!
//! ```json
//! {
//!   "type": "about:blank",
//!   "title": "Forbidden",
//!   "status": 403,
//!   "code": "tenant_mismatch",
//!   "detail": "the Tenant does not match the token's Tenant"
//! }
//! ```
//!
//! `type` is `about:blank`, so `title` is the status's reason phrase
//! (RFC 9457 section 4.2.1). `code` is the stable string of
//! [`ErrorCode`], the same one the bindings put on their exceptions, and is
//! what a client matches on. `detail` is for a person and may change.
//!
//! [`status`] maps each code to one HTTP status. A route the server does not
//! have is `404`, a method other than `POST` is `405` and a body over the
//! size limit is `413`, each with the code `invalid_request`.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gnomon::api::{ApiError, ErrorCode};
use serde_json::json;

/// The media type of a problem details body.
pub const CONTENT_TYPE: &str = "application/problem+json";

/// The HTTP status of each code. `ErrorCode` is non-exhaustive, so a new code
/// builds without being named here, as `500`. The test of every code's status
/// compares each code of `ErrorCode::ALL` with a literal table, so it fails
/// until someone gives the new code its status there.
pub fn status(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::InvalidRequest | ErrorCode::TenantRequired => StatusCode::BAD_REQUEST,
        ErrorCode::Unauthenticated => StatusCode::UNAUTHORIZED,
        ErrorCode::Forbidden | ErrorCode::TenantMismatch => StatusCode::FORBIDDEN,
        ErrorCode::KindConflict
        | ErrorCode::Conflict
        | ErrorCode::StageClaimLost
        | ErrorCode::EpisodeIdReused => StatusCode::CONFLICT,
        ErrorCode::InvalidKind
        | ErrorCode::InvalidWrite
        | ErrorCode::BackgroundUnreadable
        | ErrorCode::BackgroundOtherScope
        | ErrorCode::TooMuchBackground => StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::Unavailable | ErrorCode::RolledBack | ErrorCode::SchemaVersion => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        // The server's own failures, `invalid_embedding_dimension`,
        // `invalid_connection` and `database`, and, `ErrorCode` being
        // non-exhaustive, a code this match does not name.
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// One problem details response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub status: StatusCode,
    pub code: ErrorCode,
    pub detail: String,
    /// The seconds to put in `Retry-After`, for `rate_limited`.
    pub retry_after: Option<u64>,
}

impl Problem {
    /// A problem with the status of its code.
    pub fn new(code: ErrorCode, detail: impl Into<String>) -> Problem {
        Problem {
            status: status(code),
            code,
            detail: detail.into(),
            retry_after: None,
        }
    }

    /// `404`: no operation has this route.
    pub fn no_route(path: &str) -> Problem {
        Problem {
            status: StatusCode::NOT_FOUND,
            ..Problem::new(
                ErrorCode::InvalidRequest,
                format!("there is no route {path}; each operation is POST /v1/<operation>"),
            )
        }
    }

    /// `413`: the body is larger than `server.max_body_bytes`.
    pub fn too_large(limit: usize) -> Problem {
        Problem {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            ..Problem::new(
                ErrorCode::InvalidRequest,
                format!("the body is larger than the server's limit of {limit} bytes"),
            )
        }
    }

    /// `503`: the server already runs `server.max_requests_in_flight`
    /// requests, so this one is refused at once and not queued (ADR-0030). It
    /// is `unavailable`, so a client knows it can call again, and
    /// `Retry-After` is one second.
    pub fn at_capacity() -> Problem {
        Problem {
            retry_after: Some(1),
            ..Problem::new(
                ErrorCode::Unavailable,
                "the server is running as many requests as it allows; call again shortly",
            )
        }
    }

    /// `500`: a handler panicked. The server logs that it did at `error`,
    /// with none of the panic's message, which could hold a stored value or a
    /// value from the request. The panic hook logs where it happened. The
    /// response carries the fixed detail of `database`, the code of the
    /// server's own failures, which names nothing about the panic
    /// (ADR-0030).
    pub fn from_panic() -> Problem {
        tracing::error!("a handler panicked");
        let code = ErrorCode::Database;
        Problem::new(
            code,
            code.fixed_detail()
                .expect("the code of the server's own failures has a fixed detail"),
        )
    }

    /// `401`: the request carries no bearer token (ADR-0030).
    pub fn no_bearer_token() -> Problem {
        Problem::new(
            ErrorCode::Unauthenticated,
            "the request has no bearer token",
        )
    }

    /// `401`: the token was refused. The detail is the same whichever check
    /// failed, so a caller cannot tell which one to get around (ADR-0030).
    pub fn token_refused() -> Problem {
        Problem::new(ErrorCode::Unauthenticated, "the token was refused")
    }

    /// `405`: every route takes `POST` only.
    pub fn method_not_allowed() -> Problem {
        Problem {
            status: StatusCode::METHOD_NOT_ALLOWED,
            ..Problem::new(ErrorCode::InvalidRequest, "every route takes POST only")
        }
    }
}

impl From<ApiError> for Problem {
    fn from(error: ApiError) -> Problem {
        let code = error.code();
        // The error's own text can name a host, a table, a function, a policy
        // or a value from a request, so the response gets the public detail
        // (spec #281) and the log gets the code and the SQLSTATE, and no text
        // that could hold a value from a request.
        let sqlstate = match &error {
            ApiError::Store(e) => e.sqlstate().map(str::to_owned),
            _ => None,
        };
        match logged(code) {
            Logged::Warn => tracing::warn!(code = code.as_str(), sqlstate, "a call failed"),
            Logged::Error => tracing::error!(code = code.as_str(), sqlstate, "a call failed"),
            Logged::Not => {}
        }
        let detail = error.public_detail();
        let mut problem = Problem::new(code, detail);
        if let ApiError::RateLimited { retry_after } = &error {
            // Retry-After counts whole seconds, so a part of one rounds up.
            problem.retry_after =
                Some(retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0));
        }
        problem
    }
}

/// How the server logs a failed call: the private part of a redacted error,
/// at the level [`chosen_level`] gives its code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Logged {
    Warn,
    Error,
    /// The response shows the error's own text, so none of it is redacted
    /// and there is no private part to log.
    Not,
}

/// The level a failed call of `code` is logged at.
fn logged(code: ErrorCode) -> Logged {
    // `ErrorCode` is non-exhaustive. A code the core adds later has no level
    // chosen until it is listed in `chosen_level`, and is logged at `error`
    // until then, so its private part is never lost.
    chosen_level(code).unwrap_or(Logged::Error)
}

/// The level chosen for each code, one by one, or `None` for a code no one
/// has chosen one for. Which codes are redacted is
/// `ErrorCode::fixed_detail`'s to say. The table test below fails on a
/// code with no level, and on a redacted code that is not logged.
fn chosen_level(code: ErrorCode) -> Option<Logged> {
    match code {
        // A caller's refusal or a race the caller can run again.
        ErrorCode::Forbidden | ErrorCode::Conflict => Some(Logged::Warn),
        // The server's own trouble.
        ErrorCode::Database | ErrorCode::InvalidConnection => Some(Logged::Error),
        ErrorCode::SchemaVersion
        | ErrorCode::InvalidEmbeddingDimension
        | ErrorCode::InvalidKind
        | ErrorCode::KindConflict
        | ErrorCode::InvalidWrite
        | ErrorCode::TenantRequired
        | ErrorCode::TenantMismatch
        | ErrorCode::StageClaimLost
        | ErrorCode::Unavailable
        | ErrorCode::RolledBack
        | ErrorCode::EpisodeIdReused
        | ErrorCode::BackgroundUnreadable
        | ErrorCode::BackgroundOtherScope
        | ErrorCode::TooMuchBackground
        | ErrorCode::InvalidRequest
        | ErrorCode::RateLimited
        | ErrorCode::Unauthenticated => Some(Logged::Not),
        _ => None,
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let body = json!({
            "type": "about:blank",
            "title": self.status.canonical_reason().unwrap_or("Error"),
            "status": self.status.as_u16(),
            "code": self.code.as_str(),
            "detail": self.detail,
        });
        let mut response = (self.status, body.to_string()).into_response();
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(CONTENT_TYPE));
        if self.code == ErrorCode::Unauthenticated {
            // RFC 6750 section 3: a refused or missing bearer token names
            // the scheme. MCP's challenge adds its metadata URL (ADR-0019).
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        if let Some(seconds) = self.retry_after {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        if self.status == StatusCode::METHOD_NOT_ALLOWED {
            headers.insert(header::ALLOW, HeaderValue::from_static("POST"));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The statuses and the redacted details are part of the API: this table
    /// is the literal, so a change fails here and not in a client. The third
    /// member is the fixed public detail of a code, or `None` where the
    /// error shows its own text, and the last is the level its private part
    /// is logged at, chosen for each redacted code.
    #[test]
    fn each_code_has_its_status_its_public_detail_and_its_log_level() {
        let table: Vec<(&str, u16, Option<&str>, Option<Logged>)> = ErrorCode::ALL
            .iter()
            .map(|c| {
                (
                    c.as_str(),
                    status(*c).as_u16(),
                    c.fixed_detail(),
                    chosen_level(*c),
                )
            })
            .collect();
        let redacted = Some("the call could not be completed");
        let conflict = Some(
            "a concurrent transaction conflicted and nothing was saved; \
             the call can run again",
        );
        let forbidden = Some("the caller may not make this call");
        assert_eq!(
            table,
            [
                ("schema_version", 503, None, Some(Logged::Not)),
                ("invalid_embedding_dimension", 500, None, Some(Logged::Not)),
                ("invalid_kind", 422, None, Some(Logged::Not)),
                ("kind_conflict", 409, None, Some(Logged::Not)),
                ("invalid_write", 422, None, Some(Logged::Not)),
                ("tenant_required", 400, None, Some(Logged::Not)),
                ("tenant_mismatch", 403, None, Some(Logged::Not)),
                ("invalid_connection", 500, redacted, Some(Logged::Error)),
                ("stage_claim_lost", 409, None, Some(Logged::Not)),
                ("forbidden", 403, forbidden, Some(Logged::Warn)),
                ("conflict", 409, conflict, Some(Logged::Warn)),
                ("unavailable", 503, None, Some(Logged::Not)),
                ("rolled_back", 503, None, Some(Logged::Not)),
                ("database", 500, redacted, Some(Logged::Error)),
                ("episode_id_reused", 409, None, Some(Logged::Not)),
                ("background_unreadable", 422, None, Some(Logged::Not)),
                ("background_other_scope", 422, None, Some(Logged::Not)),
                ("too_much_background", 422, None, Some(Logged::Not)),
                ("invalid_request", 400, None, Some(Logged::Not)),
                ("rate_limited", 429, None, Some(Logged::Not)),
                ("unauthenticated", 401, None, Some(Logged::Not)),
            ]
        );
        // A redacted code's private part is logged, and only a redacted one
        // has a private part.
        for code in ErrorCode::ALL {
            assert_eq!(
                logged(code) == Logged::Not,
                code.fixed_detail().is_none(),
                "{code:?}"
            );
        }
    }

    /// A database error can quote a table, a function, a policy or a value
    /// from the request, so the response gets the fixed text of its code and
    /// none of the error's own.
    #[test]
    fn a_response_carries_the_public_detail_and_none_of_the_private_text() {
        let postgres = || gnomon::DatabaseError::unknown_setting("secret_table");
        let private = postgres().to_string();
        for (error, code, fixed) in [
            (
                gnomon::Error::Database(postgres()),
                ErrorCode::Database,
                "the call could not be completed",
            ),
            (
                gnomon::Error::UnexpectedRow(format!(
                    "gnomon.read_node, column scope: {}",
                    postgres()
                )),
                ErrorCode::Database,
                "the call could not be completed",
            ),
            (
                gnomon::Error::InvalidConnection("postgres://u:hunter2@db".into()),
                ErrorCode::InvalidConnection,
                "the call could not be completed",
            ),
            (
                gnomon::Error::Forbidden(postgres()),
                ErrorCode::Forbidden,
                "the caller may not make this call",
            ),
            (
                gnomon::Error::Conflict(postgres()),
                ErrorCode::Conflict,
                "a concurrent transaction conflicted and nothing was saved; \
                 the call can run again",
            ),
        ] {
            let problem = Problem::from(ApiError::Store(error));
            assert_eq!(problem.code, code);
            assert_eq!(problem.detail, fixed);
            assert!(!problem.detail.contains(&private) && !problem.detail.contains("hunter2"));
        }
    }

    /// The log of a redacted error holds its code and, where Postgres gave
    /// one, its SQLSTATE, and none of the error's text. A failure of the
    /// server's own, `database` and `invalid_connection`, is logged at
    /// `error`, and a refusal or a race the caller can run again at `warn`.
    #[test]
    fn a_redacted_error_logs_its_code_and_no_text() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Buffer(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buffer {
            type Writer = Buffer;
            fn make_writer(&'a self) -> Buffer {
                self.clone()
            }
        }

        let logged = |error: gnomon::Error| {
            let buffer = Buffer::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(buffer.clone())
                .with_ansi(false)
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                let _problem = Problem::from(ApiError::Store(error));
            });
            let bytes = buffer.0.lock().unwrap().clone();
            String::from_utf8(bytes).unwrap()
        };
        let postgres = || gnomon::DatabaseError::unknown_setting("secret_table");
        let private = postgres().to_string();

        // A code that shows its own text has no private part to log.
        assert_eq!(logged(gnomon::Error::RolledBack), "");

        let line = logged(gnomon::Error::Database(postgres()));
        assert!(
            line.contains("ERROR") && line.contains("code=\"database\""),
            "{line}"
        );
        let line = logged(gnomon::Error::InvalidConnection(
            "postgres://u:hunter2@db".into(),
        ));
        assert!(
            line.contains("ERROR") && line.contains("code=\"invalid_connection\""),
            "{line}"
        );
        assert!(!line.contains("hunter2"), "{line}");
        for (error, code) in [
            (gnomon::Error::Forbidden(postgres()), "forbidden"),
            (gnomon::Error::Conflict(postgres()), "conflict"),
        ] {
            let line = logged(error);
            assert!(
                line.contains("WARN") && line.contains(&format!("code=\"{code}\"")),
                "{line}"
            );
            assert!(
                !line.contains(&private) && !line.contains("secret_table"),
                "{line}"
            );
        }
    }

    /// Every other code keeps the text of its error.
    #[test]
    fn a_response_for_any_other_code_keeps_the_text_of_its_error() {
        let error = ApiError::InvalidRequest("a time is not RFC 3339".into());
        let text = error.to_string();
        assert_eq!(Problem::from(error).detail, text);
    }

    #[test]
    fn a_rate_limit_says_when_to_retry_in_whole_seconds() {
        let problem = Problem::from(ApiError::RateLimited {
            retry_after: std::time::Duration::from_millis(2500),
        });
        let response = problem.into_response();
        assert_eq!(response.status(), 429);
        assert_eq!(response.headers()[header::RETRY_AFTER], "3");
        assert_eq!(response.headers()[header::CONTENT_TYPE], CONTENT_TYPE);
        // A whole number of seconds is not rounded up.
        let problem = Problem::from(ApiError::RateLimited {
            retry_after: std::time::Duration::from_secs(2),
        });
        assert_eq!(problem.into_response().headers()[header::RETRY_AFTER], "2");
    }

    /// Connection settings can name a host or a password, so the caller
    /// gets the code and none of the text.
    #[test]
    fn the_caller_gets_no_text_of_a_connection_error() {
        let error =
            gnomon::Error::InvalidConnection("postgres://gnomon:hunter2@db.internal".into());
        let problem = Problem::from(ApiError::Store(error));
        assert_eq!(problem.code, ErrorCode::InvalidConnection);
        assert_eq!(problem.detail, "the call could not be completed");
    }

    /// A request over the cap is `unavailable` with `Retry-After: 1`, so a
    /// client backs off and calls again.
    #[test]
    fn a_request_over_the_cap_is_a_503_that_says_to_retry_in_a_second() {
        let response = Problem::at_capacity().into_response();
        assert_eq!(response.status(), 503);
        assert_eq!(response.headers()[header::RETRY_AFTER], "1");
        assert_eq!(response.headers()[header::CONTENT_TYPE], CONTENT_TYPE);
        assert_eq!(Problem::at_capacity().code, ErrorCode::Unavailable);
        // Only `unavailable` and `rate_limited` ask a client to wait.
        assert_eq!(response.headers().get(header::WWW_AUTHENTICATE), None);
    }

    /// A panic is a 500 with the fixed detail of the server's own failures.
    #[test]
    fn a_panic_is_a_500_with_a_fixed_detail() {
        let problem = Problem::from_panic();
        assert_eq!(problem.status, 500);
        assert_eq!(problem.code, ErrorCode::Database);
        assert_eq!(problem.detail, "the call could not be completed");
        assert_eq!(problem.retry_after, None);
    }

    /// Only a 405 says which method the route takes.
    #[test]
    fn only_a_405_has_an_allow_header() {
        let response = Problem::method_not_allowed().into_response();
        assert_eq!(response.status(), 405);
        assert_eq!(response.headers()[header::ALLOW], "POST");
        let response = Problem::new(ErrorCode::InvalidRequest, "no").into_response();
        assert_eq!(response.status(), 400);
        assert_eq!(response.headers().get(header::ALLOW), None);
    }
}
