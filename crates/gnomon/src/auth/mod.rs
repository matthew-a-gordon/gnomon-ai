//! The one JWT verification path (ADR-0018, RFC 8725).
//!
//! The HTTP API, MCP and the queue routes verify every token through
//! [`Verifier::verify`], which reads its issuers from the configuration
//! ([`IssuerConfig`]). The verifier does not interpret claims. It returns them
//! whole in [`Verified`], to go to [`Store::as_user`](crate::Store::as_user)
//! unchanged, and the deployment's `gnomon.tenant_id()` and
//! `gnomon.allowed_scopes()` resolve the Tenant and the Scopes from them
//! (ADR-0005). The one claim it reads itself is the Tenant at the issuer's
//! `tenant_claim` path, and only to compare it with a Tenant that the call
//! names ([`Verified::check_tenant`]).
//!
//! # What a token must be
//!
//! A token is refused, with an [`AuthError`] that names no value of the
//! token, unless all of these hold:
//!
//! - It has three parts, a header that is a JSON object without `crit`, and
//!   a payload that is a JSON object. `jku`, `jwk`, `x5u` and `x5c` in the
//!   header are never read, so a token cannot name its own key.
//! - Its `alg` is, exactly as written, in its issuer's allowlist. `none` is
//!   in no allowlist, a JWKS issuer allows no HMAC algorithm, and a secret
//!   issuer allows only HS256, so a token signed with an asymmetric key's
//!   public bytes as a shared secret meets no key (RFC 8725 section 2.1).
//! - Its `iss` is an exact match of one configured issuer, and its `aud`
//!   names an audience that route accepts ([`Route`]).
//! - Its `typ` matches the issuer's `typ`, when the issuer names one.
//! - For a JWKS issuer, its `kid` names a key that is of the key type its
//!   `alg` uses, and the signature verifies under that key.
//! - It has `exp`, which has not passed by more than [`CLOCK_SKEW`], and an
//!   `nbf`, when it has one, that is not further ahead than [`CLOCK_SKEW`].
//!
//! There is no `jti` replay store in the first release (ADR-0018).
//!
//! # Keys
//!
//! A JWKS is fetched by URL with no redirect, a time limit and a size limit,
//! cached for the issuer's `jwks_cache_seconds`, and read again when a token
//! names a `kid` the cache lacks, at most once for each
//! `jwks_refresh_cooldown_seconds`. A rotation takes effect with no restart.
//! The cache keeps only keys of the key types the issuer's algorithms use,
//! so an `oct` key in a JWKS is dropped.

mod issuer;
mod keys;

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{DecodingKey, Validation, decode};
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::TenantId;
use crate::config::ConfigError;
use crate::model::http::client_builder;

pub use issuer::{
    DEFAULT_JWKS_CACHE_SECONDS, DEFAULT_JWKS_REFRESH_COOLDOWN_SECONDS, DEFAULT_TENANT_CLAIM,
    IssuerConfig, JwksUrl, MIN_SECRET_BYTES, SigningAlgorithm, validate_issuers,
};
use keys::Jwks;

/// How far the clocks of the issuer and this server may differ, in either
/// direction. RFC 7519 section 4.1.4 allows "a small leeway, usually no more
/// than a few minutes", and this is two.
pub const CLOCK_SKEW: Duration = Duration::from_secs(120);

/// The longest token that is read, in bytes. A Supabase access token is
/// about 1 KiB, so this leaves room for many claims and stops a body sent
/// as a token.
const MAX_TOKEN_BYTES: usize = 16 * 1024;

/// Which routes a token is for, and so which of the issuer's audiences it
/// must name. A token issued for the MCP server is not accepted by the API,
/// and one issued for the API is not accepted by MCP (ADR-0019).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The HTTP API: the issuer's `audiences`.
    Api,
    /// The MCP endpoint: the issuer's `mcp_audience`.
    Mcp,
}

/// Why a token was refused. Its text names no part of the token: a `kid`, an
/// `iss` or a claim is chosen by whoever sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// The token is not three parts that decode to a JSON header and claims,
    /// is too long, or its header has `crit`.
    #[error("the token is malformed")]
    Malformed,
    /// The token's `alg` is not in its issuer's allowlist, or is `none`.
    #[error("the token's algorithm is not allowed")]
    Algorithm,
    /// The token has no `iss`, or one that no configured issuer has.
    #[error("the token's issuer is not accepted")]
    UnknownIssuer,
    /// The token's `typ` is not the one its issuer requires.
    #[error("the token's type is not accepted")]
    TokenType,
    /// The token has no `kid`, or its issuer has no key for it that fits its
    /// algorithm.
    #[error("the token's key is not known")]
    UnknownKey,
    /// The signature does not verify.
    #[error("the token's signature is not valid")]
    Signature,
    #[error("the token has expired")]
    Expired,
    #[error("the token is not valid yet")]
    NotYetValid,
    /// The token's `aud` names no audience the route accepts.
    #[error("the token's audience is not accepted")]
    Audience,
    /// A claim the verifier needs is missing.
    #[error("the token lacks a required claim")]
    MissingClaim,
    /// The Tenant the call names is not the one the token's claim holds.
    #[error("the Tenant does not match the token's Tenant")]
    TenantMismatch,
    /// The issuer's keys could not be fetched, and none are cached.
    #[error("the issuer's keys are not available")]
    KeysUnavailable,
}

/// A token that passed every check, with its claims as the issuer wrote
/// them.
#[derive(Debug, Clone, PartialEq)]
pub struct Verified {
    issuer: String,
    claims: Map<String, Value>,
    tenant_claim: String,
}

impl Verified {
    /// The configured `iss` the token matched.
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// Every claim of the token, unchanged.
    pub fn claims(&self) -> &Map<String, Value> {
        &self.claims
    }

    /// Every claim of the token, unchanged, to pass to
    /// [`Store::as_user`](crate::Store::as_user).
    pub fn into_claims(self) -> Map<String, Value> {
        self.claims
    }

    /// Refuses a call that names a Tenant the token does not carry
    /// (ADR-0005). `None`, a call that names no Tenant, always passes: the
    /// Store resolves the Tenant from the claims. A named Tenant must equal
    /// the UUID at the issuer's `tenant_claim` path. A token with no claim
    /// there, or one that is not a UUID, carries no Tenant, so the call is
    /// refused.
    pub fn check_tenant(&self, named: Option<TenantId>) -> Result<(), AuthError> {
        let Some(named) = named else {
            return Ok(());
        };
        match self.tenant() {
            Some(claimed) if claimed == named => Ok(()),
            _ => Err(AuthError::TenantMismatch),
        }
    }

    /// The Tenant at the issuer's `tenant_claim` path, or `None` when the
    /// token has no claim there or it is not a UUID.
    pub fn tenant(&self) -> Option<TenantId> {
        let mut at = None;
        for (i, key) in self.tenant_claim.split('.').enumerate() {
            at = if i == 0 {
                self.claims.get(key)
            } else {
                at.and_then(|v: &Value| v.get(key))
            };
        }
        at.and_then(Value::as_str)
            .and_then(|t| t.parse::<Uuid>().ok())
            .map(TenantId)
    }
}

enum Source {
    Jwks(Jwks),
    Secret(DecodingKey),
}

struct Issuer {
    config: IssuerConfig,
    source: Source,
}

/// The verifier: every issuer of the configuration and their keys. It is
/// built once and shared, and makes no connection until a token needs a key.
pub struct Verifier {
    issuers: HashMap<String, Issuer>,
}

impl std::fmt::Debug for Verifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Verifier")
            .field("issuers", &self.issuers.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    typ: Option<String>,
    #[serde(default)]
    crit: Option<Value>,
}

#[derive(Deserialize)]
struct Unverified {
    #[serde(default)]
    iss: Option<Value>,
}

impl Verifier {
    /// Builds the verifier for `issuers`, reading each shared secret from this
    /// process's environment.
    pub fn new(issuers: &[IssuerConfig]) -> Result<Verifier, ConfigError> {
        Verifier::with_env(issuers, |name| std::env::var(name).ok())
    }

    /// Builds the verifier, reading each shared secret from `env`, which
    /// returns the value of the variable it is asked for.
    pub fn with_env(
        issuers: &[IssuerConfig],
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Verifier, ConfigError> {
        validate_issuers(issuers)?;
        let http = client_builder()?
            .build()
            .map_err(|_| ConfigError::new("the HTTP client cannot be built"))?;
        let mut built = HashMap::new();
        for (i, config) in issuers.iter().enumerate() {
            let source = match (&config.jwks_url, &config.hs256_secret_env) {
                (Some(url), _) => Source::Jwks(Jwks::new(
                    url.as_str().to_owned(),
                    config.algorithms.clone(),
                    config.cache_ttl(),
                    config.cooldown(),
                    http.clone(),
                )),
                (None, Some(variable)) => {
                    let secret = env(variable.as_str()).ok_or_else(|| {
                        ConfigError::new(format_args!(
                            "issuers[{i}]: {} is not set",
                            variable.as_str()
                        ))
                    })?;
                    if secret.len() < MIN_SECRET_BYTES {
                        return Err(ConfigError::new(format_args!(
                            "issuers[{i}]: the secret in {} is shorter than {MIN_SECRET_BYTES} bytes",
                            variable.as_str()
                        )));
                    }
                    Source::Secret(DecodingKey::from_secret(secret.as_bytes()).map_err(|_| {
                        ConfigError::new(format_args!(
                            "issuers[{i}]: the secret in {} cannot be used",
                            variable.as_str()
                        ))
                    })?)
                }
                (None, None) => unreachable!("validate_issuers needs a key source"),
            };
            built.insert(
                config.iss.clone(),
                Issuer {
                    config: config.clone(),
                    source,
                },
            );
        }
        Ok(Verifier { issuers: built })
    }

    /// Fetches every JWKS now. A server calls this at start, so readiness
    /// does not wait for the first token.
    pub async fn warm(&self) {
        for issuer in self.issuers.values() {
            if let Source::Jwks(jwks) = &issuer.source {
                jwks.warm().await;
            }
        }
    }

    /// Whether every JWKS issuer has loaded its keys at least once. A later
    /// failed refresh does not change it (#49, story 44).
    pub fn is_loaded(&self) -> bool {
        self.issuers.values().all(|issuer| match &issuer.source {
            Source::Jwks(jwks) => jwks.is_loaded(),
            Source::Secret(_) => true,
        })
    }

    /// The `iss` of every configured issuer, in no order. MCP's protected
    /// resource metadata lists them (ADR-0019).
    pub fn issuers(&self) -> impl Iterator<Item = &str> {
        self.issuers.keys().map(String::as_str)
    }

    /// Verifies `token` for `route` and returns its claims.
    pub async fn verify(&self, token: &str, route: Route) -> Result<Verified, AuthError> {
        if token.len() > MAX_TOKEN_BYTES {
            return Err(AuthError::Malformed);
        }
        let mut parts = token.split('.');
        let (Some(header), Some(payload), Some(_signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AuthError::Malformed);
        };
        let header: Header = decode_part(header)?;
        if header.crit.is_some() {
            // RFC 7515 section 4.1.11: a token that requires an extension the
            // verifier does not understand is refused, and this one
            // understands none.
            return Err(AuthError::Malformed);
        }
        let unverified: Unverified = decode_part(payload)?;
        let Some(Value::String(iss)) = unverified.iss else {
            return Err(AuthError::UnknownIssuer);
        };
        let issuer = self.issuers.get(&iss).ok_or(AuthError::UnknownIssuer)?;
        let config = &issuer.config;

        let alg = SigningAlgorithm::from_header(&header.alg)
            .filter(|alg| config.algorithms.contains(alg))
            .ok_or(AuthError::Algorithm)?;
        if let Some(required) = &config.typ
            && !header
                .typ
                .as_deref()
                .is_some_and(|typ| typ.eq_ignore_ascii_case(required))
        {
            return Err(AuthError::TokenType);
        }
        let key = match &issuer.source {
            Source::Secret(key) => key.clone(),
            Source::Jwks(jwks) => {
                let kid = header.kid.as_deref().ok_or(AuthError::UnknownKey)?;
                jwks.key(kid, alg).await?
            }
        };

        let mut validation = Validation::new(alg.jwt());
        validation.leeway = CLOCK_SKEW.as_secs();
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.validate_aud = true;
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.set_issuer(&[config.iss.as_str()]);
        match route {
            Route::Api => validation.set_audience(&config.audiences),
            Route::Mcp => validation.set_audience(&[config.mcp_audience.as_str()]),
        }
        let data =
            decode::<Map<String, Value>>(token, &key, &validation).map_err(|e| match e.kind() {
                ErrorKind::ExpiredSignature => AuthError::Expired,
                ErrorKind::ImmatureSignature => AuthError::NotYetValid,
                ErrorKind::InvalidAudience => AuthError::Audience,
                ErrorKind::InvalidIssuer => AuthError::UnknownIssuer,
                ErrorKind::MissingRequiredClaim(_) => AuthError::MissingClaim,
                ErrorKind::InvalidAlgorithm | ErrorKind::MissingAlgorithm => AuthError::Algorithm,
                ErrorKind::InvalidSignature => AuthError::Signature,
                _ => AuthError::Malformed,
            })?;
        Ok(Verified {
            issuer: config.iss.clone(),
            claims: data.claims,
            tenant_claim: config.tenant_claim.clone(),
        })
    }
}

/// Reads one base64url part of a token as a JSON object.
fn decode_part<T: for<'de> Deserialize<'de>>(part: &str) -> Result<T, AuthError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(part)
        .map_err(|_| AuthError::Malformed)?;
    serde_json::from_slice(&bytes).map_err(|_| AuthError::Malformed)
}
