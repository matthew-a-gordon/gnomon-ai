//! One accepted issuer, as the configuration lists it (ADR-0018).

use std::collections::BTreeSet;
use std::time::Duration;

use jsonwebtoken::Algorithm;
use serde::Deserialize;

use super::worker::WorkerPublicKey;
use crate::config::{ConfigError, KeyVariable};

/// The shortest shared secret an HS256 issuer may have, in bytes. RFC 8725
/// section 3.5 says a human-memorable password must not be a MAC key, and
/// PostgREST asks for 32 characters, so 32 bytes is the floor here too.
pub const MIN_SECRET_BYTES: usize = 32;

/// The default claim path the Tenant is read from (ADR-0018, ADR-0005).
pub const DEFAULT_TENANT_CLAIM: &str = "app_metadata.tenant_id";

/// How long a fetched JWKS is used before the next lookup fetches it again.
/// Supabase serves its JWKS with a 10-minute `max-age` and says not to cache
/// it for longer (`docs/research/jwt.md`).
pub const DEFAULT_JWKS_CACHE_SECONDS: u64 = 600;

/// The longest `jwks_cache_seconds` an issuer may set (#49): an hour, so a
/// key the issuer withdraws stops working within an hour whatever the
/// configuration says. A longer setting is refused when the configuration
/// loads.
pub const MAX_JWKS_CACHE_SECONDS: u64 = 3600;

/// The shortest time between two fetches of one issuer's JWKS when a token
/// names a `kid` the cache lacks, so a caller who invents `kid`s cannot make
/// the server fetch at will. jwtk's default is also 30 seconds.
pub const DEFAULT_JWKS_REFRESH_COOLDOWN_SECONDS: u64 = 30;

/// A signature algorithm an issuer may allow. `none` is not one, and the
/// HMAC family has only HS256, which only an issuer with a shared secret
/// may list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[non_exhaustive]
pub enum SigningAlgorithm {
    /// ECDSA on P-256 with SHA-256.
    ES256,
    /// ECDSA on P-384 with SHA-384.
    ES384,
    /// EdDSA on Ed25519 (RFC 8037).
    EdDSA,
    /// RSASSA-PKCS1-v1_5 with SHA-256.
    RS256,
    /// RSASSA-PKCS1-v1_5 with SHA-384.
    RS384,
    /// RSASSA-PKCS1-v1_5 with SHA-512.
    RS512,
    /// RSASSA-PSS with SHA-256.
    PS256,
    /// RSASSA-PSS with SHA-384.
    PS384,
    /// RSASSA-PSS with SHA-512.
    PS512,
    /// HMAC with SHA-256, under the issuer's shared secret.
    HS256,
}

impl SigningAlgorithm {
    /// The algorithm named by a token's `alg` header, exactly as written:
    /// `none`, `None` and `hs256` are not algorithms.
    pub(crate) fn from_header(alg: &str) -> Option<SigningAlgorithm> {
        Some(match alg {
            "ES256" => SigningAlgorithm::ES256,
            "ES384" => SigningAlgorithm::ES384,
            "EdDSA" => SigningAlgorithm::EdDSA,
            "RS256" => SigningAlgorithm::RS256,
            "RS384" => SigningAlgorithm::RS384,
            "RS512" => SigningAlgorithm::RS512,
            "PS256" => SigningAlgorithm::PS256,
            "PS384" => SigningAlgorithm::PS384,
            "PS512" => SigningAlgorithm::PS512,
            "HS256" => SigningAlgorithm::HS256,
            _ => return None,
        })
    }

    pub(crate) fn jwt(self) -> Algorithm {
        match self {
            SigningAlgorithm::ES256 => Algorithm::ES256,
            SigningAlgorithm::ES384 => Algorithm::ES384,
            SigningAlgorithm::EdDSA => Algorithm::EdDSA,
            SigningAlgorithm::RS256 => Algorithm::RS256,
            SigningAlgorithm::RS384 => Algorithm::RS384,
            SigningAlgorithm::RS512 => Algorithm::RS512,
            SigningAlgorithm::PS256 => Algorithm::PS256,
            SigningAlgorithm::PS384 => Algorithm::PS384,
            SigningAlgorithm::PS512 => Algorithm::PS512,
            SigningAlgorithm::HS256 => Algorithm::HS256,
        }
    }

    pub(crate) fn is_symmetric(self) -> bool {
        self == SigningAlgorithm::HS256
    }
}

/// An `https` URL, or an `http` one for a loopback host (a JWKS served on
/// the same machine, as a test does), with no user name, password, query or
/// fragment. A key set fetched over plain `http` from another host could be
/// replaced on the way, and RFC 7517 section 9.1 says to trust a key no more
/// than the way it was obtained.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct JwksUrl(String);

impl JwksUrl {
    /// The URL, as it was written.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the host is `localhost` or a loopback address: the JWKS is on
    /// the same machine.
    pub fn is_loopback(&self) -> bool {
        reqwest::Url::parse(&self.0).is_ok_and(|url| is_loopback(&url))
    }
}

impl TryFrom<String> for JwksUrl {
    type Error = &'static str;

    fn try_from(url: String) -> Result<JwksUrl, &'static str> {
        let parsed = reqwest::Url::parse(&url).map_err(|_| "it must be a URL")?;
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err("it must have no user name, password, query or fragment");
        }
        match parsed.scheme() {
            "https" => Ok(JwksUrl(url)),
            "http" if is_loopback(&parsed) => Ok(JwksUrl(url)),
            "http" => Err("it must be an https URL, or an http URL for a loopback host"),
            _ => Err("it must be an https URL"),
        }
    }
}

fn is_loopback(url: &reqwest::Url) -> bool {
    use std::net::IpAddr;
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

/// One entry of the configuration's `issuers` list.
///
/// ```toml
/// [[issuers]]
/// iss = "https://project.example/auth/v1"
/// jwks_url = "https://project.example/auth/v1/.well-known/jwks.json"
/// audiences = ["authenticated"]
/// mcp_audience = "https://gnomon.example/mcp"
/// algorithms = ["ES256"]
/// ```
///
/// An entry names exactly one key source. `jwks_url` is the default: the
/// keys are asymmetric, the server holds no signing secret, and a key
/// rotation is a change to the JWKS. `hs256_secret_env` is the opt-in to a
/// shared secret, for a deployment that has nothing else. It names the
/// environment variable that holds the secret, never the secret, and an
/// entry that has it allows HS256 and nothing else.
///
/// # A worker issuer
///
/// An entry with `worker = true` issues worker tokens, which the queue
/// routes accept and no other route does (ADR-0018). Its key source is
/// `public_keys`, the public halves of the Ed25519 or P-256 keys that the
/// deployment signs with and no user issuer shares, each under a `kid`, and
/// only a worker issuer has them. A token names its key by `kid`. It names
/// a `typ` that no user issuer names, audiences that no user issuer
/// accepts, and no `mcp_audience`, since MCP refuses worker tokens:
///
/// ```toml
/// [[issuers]]
/// iss = "https://gnomon.example/worker"
/// worker = true
/// audiences = ["gnomon-queue"]
/// algorithms = ["EdDSA"]
/// typ = "gnomon-worker+jwt"
///
/// [[issuers.public_keys]]
/// kid = "2026-12"
/// pem = """
/// -----BEGIN PUBLIC KEY-----
/// MCowBQYDK2VwAyEA...
/// -----END PUBLIC KEY-----
/// """
/// ```
///
/// A key rotation is a change to the list: add the new key under a new
/// `kid`, restart, mint with it (`gnomon token mint-worker --kid`), and
/// remove the old key once the last token it signed has expired, at most
/// [`MAX_WORKER_TOKEN_SECONDS`](super::MAX_WORKER_TOKEN_SECONDS) later.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct IssuerConfig {
    /// The `iss` claim of the tokens this entry accepts, matched exactly.
    pub iss: String,
    /// Where the issuer publishes its public keys, fetched by URL and looked
    /// up by `kid`.
    #[serde(default)]
    pub jwks_url: Option<JwksUrl>,
    /// The variable that holds a shared secret of at least
    /// [`MIN_SECRET_BYTES`] bytes. Setting it is the opt-in to HS256.
    #[serde(default)]
    pub hs256_secret_env: Option<KeyVariable>,
    /// A worker issuer's public keys, each as PEM under its `kid`. Only a
    /// worker issuer has them, and it has at least one.
    #[serde(default)]
    pub public_keys: Vec<WorkerPublicKey>,
    /// Whether the entry issues worker tokens, for the queue routes, rather
    /// than user tokens, for every other route. Defaults to `false`.
    #[serde(default)]
    pub worker: bool,
    /// The `aud` values the entry's routes accept: the API's for a user
    /// issuer, the queue routes' for a worker issuer. A token must name one.
    pub audiences: Vec<String>,
    /// The `aud` value the MCP route accepts, the server's own resource
    /// identifier (ADR-0019). A user issuer needs one, and it is not in
    /// `audiences`, so a token issued for one is not accepted on the other's
    /// routes. When `mcp.resource` is set, it must be that URL. A worker
    /// issuer has none.
    #[serde(default)]
    pub mcp_audience: Option<String>,
    /// The algorithms the issuer's tokens may use. Each key is used with one
    /// algorithm family (RFC 8725 section 3.1): a JWKS issuer lists
    /// asymmetric algorithms, a secret issuer lists `HS256`.
    pub algorithms: Vec<SigningAlgorithm>,
    /// The `typ` header every token must carry, compared without regard to
    /// case. Left out, the header's `typ` is not checked.
    #[serde(default)]
    pub typ: Option<String>,
    /// The claim path the Tenant is read from, with a dot between keys. A
    /// call that names a Tenant must name this one, and a call that names
    /// none runs in it. It defaults to `app_metadata.tenant_id`. A path whose
    /// first key is `user_metadata`, which the user can edit, is refused
    /// (story 71).
    #[serde(default = "default_tenant_claim")]
    pub tenant_claim: String,
    /// How long a fetched JWKS is used, in seconds. Defaults to 600, and is
    /// at most [`MAX_JWKS_CACHE_SECONDS`].
    #[serde(default = "default_cache_seconds")]
    pub jwks_cache_seconds: u64,
    /// The shortest time between two fetches that a missing `kid` causes, in
    /// seconds. Defaults to 30. `0` allows a fetch for every lookup that
    /// misses, so it is refused unless `jwks_url` is on a loopback host, as
    /// a test's JWKS is.
    #[serde(default = "default_cooldown_seconds")]
    pub jwks_refresh_cooldown_seconds: u64,
}

fn default_tenant_claim() -> String {
    DEFAULT_TENANT_CLAIM.to_owned()
}

fn default_cache_seconds() -> u64 {
    DEFAULT_JWKS_CACHE_SECONDS
}

fn default_cooldown_seconds() -> u64 {
    DEFAULT_JWKS_REFRESH_COOLDOWN_SECONDS
}

impl IssuerConfig {
    pub(crate) fn cache_ttl(&self) -> Duration {
        Duration::from_secs(self.jwks_cache_seconds)
    }

    pub(crate) fn cooldown(&self) -> Duration {
        Duration::from_secs(self.jwks_refresh_cooldown_seconds)
    }

    /// Checks the entry holds together. A reason repeats no value, because a
    /// value can be a key put in the wrong place.
    fn check(&self) -> Result<(), &'static str> {
        let fail = Err;
        if self.iss.trim().is_empty() {
            return fail("`iss` is empty");
        }
        if self.worker {
            return self.check_worker();
        }
        if !self.public_keys.is_empty() {
            return fail("`public_keys` is for a worker issuer, one with `worker = true`");
        }
        match (&self.jwks_url, &self.hs256_secret_env) {
            (Some(_), Some(_)) => {
                return fail("name one key source, `jwks_url` or `hs256_secret_env`, not both");
            }
            (None, None) => {
                return fail("name a key source, `jwks_url` or `hs256_secret_env`");
            }
            _ => {}
        }
        if self.algorithms.is_empty() {
            return fail("`algorithms` is empty");
        }
        let distinct: BTreeSet<_> = self.algorithms.iter().collect();
        if distinct.len() != self.algorithms.len() {
            return fail("`algorithms` lists one twice");
        }
        let symmetric = self.algorithms.iter().filter(|a| a.is_symmetric()).count();
        if self.hs256_secret_env.is_some() && symmetric != self.algorithms.len() {
            return fail("an issuer with a shared secret allows HS256 and no other algorithm");
        }
        if self.jwks_url.is_some() && symmetric != 0 {
            return fail("HS256 is for an issuer with `hs256_secret_env`, not a JWKS");
        }
        if self.audiences.is_empty() || self.audiences.iter().any(|a| a.is_empty()) {
            return fail("`audiences` needs at least one non-empty audience");
        }
        let Some(mcp_audience) = &self.mcp_audience else {
            return fail("`mcp_audience` is missing");
        };
        if mcp_audience.is_empty() {
            return fail("`mcp_audience` is empty");
        }
        if self.audiences.contains(mcp_audience) {
            return fail("`mcp_audience` is also in `audiences`, so one token would serve both");
        }
        if self.typ.as_deref().is_some_and(str::is_empty) {
            return fail("`typ` is empty");
        }
        self.check_jwks_timing()?;
        self.check_tenant_claim()
    }

    fn check_jwks_timing(&self) -> Result<(), &'static str> {
        if self.jwks_cache_seconds > MAX_JWKS_CACHE_SECONDS {
            return Err("`jwks_cache_seconds` is at most 3600, an hour");
        }
        let local = self.jwks_url.as_ref().is_some_and(JwksUrl::is_loopback);
        if self.jwks_refresh_cooldown_seconds == 0 && !local {
            return Err(
                "`jwks_refresh_cooldown_seconds` is at least 1, unless the JWKS is on a loopback host",
            );
        }
        Ok(())
    }

    fn check_tenant_claim(&self) -> Result<(), &'static str> {
        if self.tenant_claim.is_empty() || self.tenant_claim.split('.').any(str::is_empty) {
            return Err("`tenant_claim` is a path of keys joined by dots");
        }
        if self.tenant_claim.split('.').next() == Some("user_metadata") {
            return Err(
                "`tenant_claim` must not lead into `user_metadata`, which the user can edit",
            );
        }
        Ok(())
    }

    /// The rules of a worker issuer on its own. [`validate_issuers`] checks
    /// that it shares nothing with a user issuer.
    fn check_worker(&self) -> Result<(), &'static str> {
        let fail = Err;
        if self.jwks_url.is_some() || self.hs256_secret_env.is_some() {
            return fail("a worker issuer's key source is `public_keys`, not a JWKS or a secret");
        }
        if self.public_keys.is_empty() {
            return fail("a worker issuer needs at least one key in `public_keys`");
        }
        let mut kids = BTreeSet::new();
        for key in &self.public_keys {
            if key.kid.is_empty() {
                return fail("every key in `public_keys` needs a non-empty `kid`");
            }
            if !kids.insert(key.kid.as_str()) {
                return fail("two keys in `public_keys` have the same `kid`");
            }
        }
        let used: BTreeSet<_> = self.public_keys.iter().map(|k| k.pem.algorithm()).collect();
        let allowed: BTreeSet<_> = self.algorithms.iter().copied().collect();
        if allowed.len() != self.algorithms.len() || allowed != used {
            return fail(
                "a worker issuer allows exactly the algorithms of its keys, each once: \
                 `EdDSA` for an Ed25519 key, `ES256` for a P-256 key",
            );
        }
        if self.audiences.is_empty() || self.audiences.iter().any(|a| a.is_empty()) {
            return fail("`audiences` needs at least one non-empty audience");
        }
        if self.mcp_audience.is_some() {
            return fail("a worker issuer has no `mcp_audience`: MCP refuses worker tokens");
        }
        if self.typ.as_deref().is_none_or(str::is_empty) {
            return fail("a worker issuer needs a `typ` of its own");
        }
        self.check_tenant_claim()
    }

    /// Why this worker issuer's tokens could pass for the user issuer
    /// `user`'s: a `typ` or an audience they share.
    fn overlaps(&self, user: &IssuerConfig) -> Option<&'static str> {
        let same_typ = match (&self.typ, &user.typ) {
            (Some(ours), Some(theirs)) => ours.eq_ignore_ascii_case(theirs),
            _ => false,
        };
        if same_typ {
            return Some("a worker issuer's `typ` is also a user issuer's");
        }
        let theirs = user.audiences.iter().chain(user.mcp_audience.as_ref());
        for audience in theirs {
            if self.audiences.contains(audience) {
                return Some("a worker issuer's audience is also a user issuer's");
            }
        }
        None
    }
}

/// Checks every entry, and that no two accept the same `iss`.
pub fn validate_issuers(issuers: &[IssuerConfig]) -> Result<(), ConfigError> {
    let mut seen = BTreeSet::new();
    for (i, issuer) in issuers.iter().enumerate() {
        issuer
            .check()
            .map_err(|reason| ConfigError::new(format_args!("issuers[{i}]: {reason}")))?;
        if !seen.insert(issuer.iss.as_str()) {
            return Err(ConfigError::new(format_args!(
                "issuers[{i}]: its `iss` is the same as an earlier issuer's"
            )));
        }
    }
    // The two trust sets share no `typ` and no audience (ADR-0018).
    for (i, worker) in issuers.iter().enumerate().filter(|(_, e)| e.worker) {
        for user in issuers.iter().filter(|e| !e.worker) {
            if let Some(reason) = worker.overlaps(user) {
                return Err(ConfigError::new(format_args!("issuers[{i}]: {reason}")));
            }
        }
    }
    Ok(())
}
