//! An issuer's public keys: the set a JWKS holds, kept only for the key types
//! the issuer's algorithms use, and the cache that fetches it.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use jsonwebtoken::DecodingKey;
use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, Jwk, PublicKeyUse};
use serde_json::Value;

use super::AuthError;
use super::issuer::SigningAlgorithm;

#[cfg(test)]
mod tests;

/// The most bytes a JWKS response may have. A real set is a few kilobytes,
/// so a larger body is an error or an attack, and is not read to the end.
const MAX_JWKS_BYTES: usize = 1024 * 1024;

/// How long a fetch of a JWKS may take, from connecting to the last byte.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// How long after its cache time a key set is still used while it cannot be
/// refreshed. A refresh that fails or hangs, because the issuer is down for a
/// while, does not stop sign-in. The bound is here so that a key the issuer
/// withdrew is not trusted for ever when the server cannot learn that it did.
const MAX_STALE: Duration = Duration::from_secs(3600);

/// What a public key is, as far as an algorithm cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    P256,
    P384,
    Ed25519,
    Rsa,
}

impl Shape {
    /// The one key type each algorithm uses, and no other (RFC 8725
    /// section 3.1: each key is used with exactly one algorithm).
    fn accepts(self, alg: SigningAlgorithm) -> bool {
        matches!(
            (self, alg),
            (Shape::P256, SigningAlgorithm::ES256)
                | (Shape::P384, SigningAlgorithm::ES384)
                | (Shape::Ed25519, SigningAlgorithm::EdDSA)
                | (
                    Shape::Rsa,
                    SigningAlgorithm::RS256
                        | SigningAlgorithm::RS384
                        | SigningAlgorithm::RS512
                        | SigningAlgorithm::PS256
                        | SigningAlgorithm::PS384
                        | SigningAlgorithm::PS512,
                )
        )
    }
}

struct Entry {
    shape: Shape,
    /// The JWK's own `alg`, when it names one. A token must use that one.
    alg: Option<String>,
    key: DecodingKey,
}

/// The usable keys of one JWKS, by `kid`.
#[derive(Default)]
pub(crate) struct KeySet {
    keys: HashMap<String, Entry>,
}

impl KeySet {
    /// Reads a JWKS and keeps a key only when it has a `kid`, is for
    /// signatures, and has a key type that one of `allowed` uses. So an `oct`
    /// key is dropped from any JWKS, as are keys of a type the issuer's
    /// algorithms do not name and keys the crate cannot read.
    /// `DecodingKey::from_jwk` builds an HMAC key from an `oct` entry
    /// (`docs/research/jwt.md`), which is why this filter is not left to the
    /// algorithm check alone. A `kid` that two keys share names neither.
    pub(crate) fn parse(body: &[u8], allowed: &[SigningAlgorithm]) -> Option<KeySet> {
        let value: Value = serde_json::from_slice(body).ok()?;
        let members = value.get("keys")?.as_array()?;
        let mut keys: HashMap<String, Entry> = HashMap::new();
        let mut repeated: Vec<String> = Vec::new();
        for member in members {
            // One unreadable key, such as one of a type this crate does not
            // know, does not stop the others (RFC 7517 section 5).
            let Ok(jwk) = serde_json::from_value::<Jwk>(member.clone()) else {
                continue;
            };
            let Some(kid) = jwk.common.key_id.clone() else {
                continue;
            };
            if jwk.common.public_key_use == Some(PublicKeyUse::Encryption) {
                continue;
            }
            let shape = match &jwk.algorithm {
                AlgorithmParameters::EllipticCurve(p) => match p.curve {
                    EllipticCurve::P256 => Shape::P256,
                    EllipticCurve::P384 => Shape::P384,
                    _ => continue,
                },
                AlgorithmParameters::OctetKeyPair(p) => match p.curve {
                    EllipticCurve::Ed25519 => Shape::Ed25519,
                    _ => continue,
                },
                AlgorithmParameters::RSA(_) => Shape::Rsa,
                // An `oct` key, a key of an unknown type, and any type a later
                // jsonwebtoken adds, which is dropped until this code names it.
                _ => continue,
            };
            if !allowed.iter().any(|alg| shape.accepts(*alg)) {
                continue;
            }
            let Ok(key) = DecodingKey::from_jwk(&jwk) else {
                continue;
            };
            let entry = Entry {
                shape,
                alg: jwk.common.key_algorithm.map(|a| a.to_string()),
                key,
            };
            if keys.insert(kid.clone(), entry).is_some() {
                repeated.push(kid);
            }
        }
        for kid in repeated {
            keys.remove(&kid);
        }
        Some(KeySet { keys })
    }

    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    /// The key for `kid`, if it is a key for `alg`: of its key type, and of
    /// the `alg` the JWK names when it names one.
    pub(crate) fn get(&self, kid: &str, alg: SigningAlgorithm) -> Option<&DecodingKey> {
        let entry = self.keys.get(kid)?;
        let named_ok = entry
            .alg
            .as_deref()
            .is_none_or(|named| Some(named) == alg_name(alg));
        (entry.shape.accepts(alg) && named_ok).then_some(&entry.key)
    }
}

fn alg_name(alg: SigningAlgorithm) -> Option<&'static str> {
    Some(match alg {
        SigningAlgorithm::ES256 => "ES256",
        SigningAlgorithm::ES384 => "ES384",
        SigningAlgorithm::EdDSA => "EdDSA",
        SigningAlgorithm::RS256 => "RS256",
        SigningAlgorithm::RS384 => "RS384",
        SigningAlgorithm::RS512 => "RS512",
        SigningAlgorithm::PS256 => "PS256",
        SigningAlgorithm::PS384 => "PS384",
        SigningAlgorithm::PS512 => "PS512",
        SigningAlgorithm::HS256 => return None,
    })
}

/// The time the cache reads: when a set was fetched, how old it is, and
/// whether a refresh is due.
///
/// A server reads the monotonic clock, and nothing outside this module can
/// set another. The cut-off at [`MAX_STALE`] is a security property, so it
/// has a test, and that test cannot wait an hour: the cache's own tests build
/// a cache on a clock they move by hand (`keys/tests.rs`). Every reading of
/// the time in the cache goes through its `clock`, so the clock a test moves
/// is the one each check reads.
#[derive(Clone, Default)]
struct Clock {
    /// The time a test has set. `None`, always so in a server, reads the
    /// monotonic clock.
    manual: Option<Arc<RwLock<Instant>>>,
}

impl Clock {
    fn now(&self) -> Instant {
        match &self.manual {
            None => Instant::now(),
            Some(at) => *at.read().unwrap_or_else(|e| e.into_inner()),
        }
    }
}

struct State {
    keys: Arc<KeySet>,
    /// When the keys were fetched. `None` until a fetch has worked.
    fetched: Option<Instant>,
    /// When a fetch last started, whether or not it worked.
    attempted: Option<Instant>,
}

/// One issuer's JWKS, fetched by URL, cached, and looked up by `kid`.
///
/// A lookup of a cached `kid` past the cache time starts its refresh on a
/// task of its own (ADR-0030). Only the server builds a
/// [`Verifier`](super::Verifier), and so a `Jwks`, so that task runs on the
/// server's runtime and never in a binding (ADR-0016).
pub(crate) struct Jwks {
    url: String,
    allowed: Vec<SigningAlgorithm>,
    ttl: Duration,
    cooldown: Duration,
    http: reqwest::Client,
    clock: Clock,
    state: RwLock<Arc<State>>,
    /// Held while a fetch runs, so a burst of lookups that miss makes one.
    /// A refresh in the background holds it from the lookup that starts it
    /// to its end, so lookups that come meanwhile start no other.
    refreshing: Arc<tokio::sync::Mutex<()>>,
}

impl Jwks {
    pub(crate) fn new(
        url: String,
        allowed: Vec<SigningAlgorithm>,
        ttl: Duration,
        cooldown: Duration,
        http: reqwest::Client,
    ) -> Jwks {
        Jwks {
            url,
            allowed,
            ttl,
            cooldown,
            http,
            clock: Clock::default(),
            state: RwLock::new(Arc::new(State {
                keys: Arc::new(KeySet::default()),
                fetched: None,
                attempted: None,
            })),
            refreshing: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// How long ago `at` was.
    fn age(&self, at: Instant) -> Duration {
        self.clock.now().saturating_duration_since(at)
    }

    fn snapshot(&self) -> Arc<State> {
        self.state.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether a fetch has worked at least once.
    pub(crate) fn is_loaded(&self) -> bool {
        self.snapshot().fetched.is_some()
    }

    /// Fetches the set now, unless a fetch started less than the cooldown
    /// ago.
    pub(crate) async fn warm(&self) {
        self.refresh_if_allowed(&self.snapshot()).await;
    }

    /// The key for a token's `kid` and algorithm.
    ///
    /// A cached key is used at once while the set is younger than
    /// [`MAX_STALE`] past its cache time. Past the cache time, that lookup
    /// also starts a refresh on a task of its own, so a JWKS host that hangs
    /// stalls no request. A `kid` the set lacks, the first load, and a set
    /// past `MAX_STALE` wait for a fetch instead. Every fetch, in the
    /// background or not, is one at a time and at most one for each cooldown.
    /// A key rotation is found the first time a token with the new `kid`
    /// arrives once the cooldown allows it, and no restart is needed.
    pub(crate) async fn key(
        self: &Arc<Self>,
        kid: &str,
        alg: SigningAlgorithm,
    ) -> Result<DecodingKey, AuthError> {
        let first = self.snapshot();
        if let Some(at) = first.fetched
            && !self.past_max_stale(at)
            && let Some(key) = first.keys.get(kid, alg)
        {
            if self.age(at) >= self.ttl {
                self.refresh_in_background(&first);
            }
            return Ok(key.clone());
        }
        self.refresh_if_allowed(&first).await;
        let state = self.snapshot();
        match state.fetched {
            None => Err(AuthError::KeysUnavailable),
            Some(at) if self.past_max_stale(at) => Err(AuthError::KeysUnavailable),
            Some(_) => state
                .keys
                .get(kid, alg)
                .cloned()
                .ok_or(AuthError::UnknownKey),
        }
    }

    /// Whether a set fetched at `at` is more than [`MAX_STALE`] past its
    /// cache time, and so no longer used.
    fn past_max_stale(&self, at: Instant) -> bool {
        // The configuration takes any cache time, so the sum saturates
        // rather than panic on a token with an invented `kid`.
        self.age(at) > self.ttl.saturating_add(MAX_STALE)
    }

    /// Whether the cooldown has passed since the fetch `seen` last started.
    fn cooldown_has_passed(&self, seen: &State) -> bool {
        seen.attempted
            .is_none_or(|at| self.age(at) >= self.cooldown)
    }

    /// Starts a refresh on a task of its own, unless the cooldown has not
    /// passed or a fetch is running. The task holds the turn from here, so
    /// the lookups that come while its fetch hangs start no other.
    fn refresh_in_background(self: &Arc<Self>, seen: &Arc<State>) {
        if !self.cooldown_has_passed(seen) {
            return;
        }
        let Ok(turn) = self.refreshing.clone().try_lock_owned() else {
            return;
        };
        let (jwks, seen) = (Arc::clone(self), Arc::clone(seen));
        tokio::spawn(async move {
            let _turn = turn;
            jwks.refresh_in_turn(&seen).await;
        });
    }

    /// Fetches, unless the cooldown has not passed since a fetch started, or
    /// another task fetched while this one waited its turn.
    async fn refresh_if_allowed(&self, seen: &State) {
        if !self.cooldown_has_passed(seen) {
            return;
        }
        let _turn = self.refreshing.lock().await;
        self.refresh_in_turn(seen).await;
    }

    /// Fetches, unless another task fetched since `seen` or the cooldown has
    /// not passed. The caller holds the turn.
    async fn refresh_in_turn(&self, seen: &State) {
        let current = self.snapshot();
        if current.attempted != seen.attempted || !self.cooldown_has_passed(&current) {
            return;
        }
        let started = self.clock.now();
        let fetched = self.fetch().await;
        let next = match fetched {
            Some(keys) => State {
                keys: Arc::new(keys),
                fetched: Some(self.clock.now()),
                attempted: Some(started),
            },
            None => State {
                keys: current.keys.clone(),
                fetched: current.fetched,
                attempted: Some(started),
            },
        };
        *self.state.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(next);
    }

    /// The set the URL serves, or `None` when it cannot be fetched or read,
    /// or holds no key this issuer can use. A set with no usable key does
    /// not replace one that has some.
    async fn fetch(&self) -> Option<KeySet> {
        let mut response = self
            .http
            .get(&self.url)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(FETCH_TIMEOUT)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_JWKS_BYTES {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        let keys = KeySet::parse(&body, &self.allowed)?;
        (keys.len() > 0).then_some(keys)
    }
}
