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

/// The HTTP status of each code. The match has no wildcard, so a new code
/// cannot ship without a status.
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
        ErrorCode::InvalidEmbeddingDimension
        | ErrorCode::InvalidConnection
        | ErrorCode::Database => StatusCode::INTERNAL_SERVER_ERROR,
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
        let detail = match code {
            // These come from the database or the deployment and can name a
            // host or quote a value, so the caller gets no more than the
            // code. The log gets the SQLSTATE, and no text that could hold a
            // value from a request.
            ErrorCode::Database | ErrorCode::InvalidConnection => {
                let sqlstate = match &error {
                    ApiError::Store(e) => e.sqlstate().map(|s| s.code().to_owned()),
                    _ => None,
                };
                tracing::error!(code = code.as_str(), sqlstate, "a call failed");
                "the server could not complete the call".to_owned()
            }
            _ => error.to_string(),
        };
        let mut problem = Problem::new(code, detail);
        if let ApiError::RateLimited { retry_after } = &error {
            // Retry-After counts whole seconds, so a part of one rounds up.
            problem.retry_after =
                Some(retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0));
        }
        problem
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

    /// The statuses are part of the API: this table is the literal, so a
    /// change fails here and not in a client.
    #[test]
    fn each_code_has_its_status() {
        let statuses: Vec<(&str, u16)> = ErrorCode::ALL
            .iter()
            .map(|c| (c.as_str(), status(*c).as_u16()))
            .collect();
        assert_eq!(
            statuses,
            [
                ("schema_version", 503),
                ("invalid_embedding_dimension", 500),
                ("invalid_kind", 422),
                ("kind_conflict", 409),
                ("invalid_write", 422),
                ("tenant_required", 400),
                ("tenant_mismatch", 403),
                ("invalid_connection", 500),
                ("stage_claim_lost", 409),
                ("forbidden", 403),
                ("conflict", 409),
                ("unavailable", 503),
                ("rolled_back", 503),
                ("database", 500),
                ("episode_id_reused", 409),
                ("background_unreadable", 422),
                ("background_other_scope", 422),
                ("too_much_background", 422),
                ("invalid_request", 400),
                ("rate_limited", 429),
                ("unauthenticated", 401),
            ]
        );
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
        assert_eq!(problem.detail, "the server could not complete the call");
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
