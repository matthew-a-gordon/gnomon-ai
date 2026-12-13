//! Worker tokens: the keys of a worker issuer, and minting a token with one
//! (ADR-0018).
//!
//! A worker issuer is an `[[issuers]]` entry with `worker = true`. Its tokens
//! are accepted on the queue routes ([`Route::Queue`](super::Route::Queue))
//! and nowhere else, and the user issuers' tokens are accepted everywhere but
//! there. The deployment holds the issuer's Ed25519 or P-256 private key and
//! the configuration lists its public half, as PEM under a `kid`, so the
//! server never holds a key that can sign. The list holds two keys while a
//! key is rotated.
//!
//! [`mint_worker_token`] is what `gnomon token mint-worker` runs. A worker
//! token's claims have the shape [`Store::as_worker`](crate::Store::as_worker)
//! gives a worker's claims, with the Tenant at the issuer's `tenant_claim`:
//!
//! ```json
//! {"iss": "...", "aud": "...", "iat": 0, "exp": 900, "role": "gnomon_worker",
//!  "app_metadata": {"tenant_id": "...", "scopes": ["support"]}}
//! ```

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jsonwebtoken::{DecodingKey, EncodingKey, Header};
use serde_json::{Map, Value};

use super::issuer::{IssuerConfig, SigningAlgorithm};
use crate::{Scope, TenantId};

/// The `role` claim every worker token carries, and no user token may.
pub const WORKER_ROLE: &str = "gnomon_worker";

/// The longest a worker token may stay valid, from the moment it is checked
/// to its `exp`. A token valid for longer is refused, so a worker token
/// cannot be minted to last. There is no replay store (ADR-0018), and this
/// bounds how long a leaked token is good for: one hour.
pub const MAX_WORKER_TOKEN_SECONDS: u64 = 3600;

/// How long a token from `gnomon token mint-worker` is valid when the
/// command is not told: 15 minutes, a few runs of a scheduled job.
pub const DEFAULT_WORKER_TOKEN_SECONDS: u64 = 900;

/// The DER prefix of an Ed25519 public key in SubjectPublicKeyInfo form
/// (RFC 8410 section 4), which the 32 bytes of the key follow.
const ED25519_SPKI: &[u8] = &[
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// The DER prefix of a P-256 public key in SubjectPublicKeyInfo form
/// (RFC 5480), which the 65 bytes of the uncompressed point follow.
const P256_SPKI: &[u8] = &[
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// The AlgorithmIdentifier of an Ed25519 private key in PKCS #8.
const ED25519_ALGORITHM: &[u8] = &[0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70];

/// The AlgorithmIdentifier of a P-256 private key in PKCS #8.
const P256_ALGORITHM: &[u8] = &[
    0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48,
    0xce, 0x3d, 0x03, 0x01, 0x07,
];

/// The bytes of a PEM block with the label `label`, or `None` when `text`
/// is not one such block.
fn pem_block(text: &str, label: &str) -> Option<Vec<u8>> {
    let body = text
        .trim()
        .strip_prefix(&format!("-----BEGIN {label}-----"))?
        .strip_suffix(&format!("-----END {label}-----"))?;
    let joined: String = body.split_whitespace().collect();
    STANDARD.decode(joined).ok()
}

/// A worker issuer's public key: an Ed25519 or P-256 key as PEM
/// SubjectPublicKeyInfo, the form `openssl pkey -pubout` writes.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicKeyPem {
    algorithm: SigningAlgorithm,
    raw: Vec<u8>,
}

impl std::fmt::Debug for PublicKeyPem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublicKeyPem")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl PublicKeyPem {
    /// The one algorithm the key signs with: `EdDSA` or `ES256`.
    pub fn algorithm(&self) -> SigningAlgorithm {
        self.algorithm
    }

    pub(crate) fn decoding_key(&self) -> DecodingKey {
        match self.algorithm {
            SigningAlgorithm::EdDSA => DecodingKey::from_ed_der(&self.raw),
            _ => DecodingKey::from_ec_der(&self.raw),
        }
    }
}

impl TryFrom<String> for PublicKeyPem {
    type Error = &'static str;

    fn try_from(text: String) -> Result<PublicKeyPem, &'static str> {
        const REFUSAL: &str = "it must be an Ed25519 or P-256 public key in PEM, \
                               `-----BEGIN PUBLIC KEY-----`";
        let der = pem_block(&text, "PUBLIC KEY").ok_or(REFUSAL)?;
        let (algorithm, raw) = if let Some(raw) = der.strip_prefix(ED25519_SPKI)
            && raw.len() == 32
        {
            (SigningAlgorithm::EdDSA, raw)
        } else if let Some(raw) = der.strip_prefix(P256_SPKI)
            && raw.len() == 65
            && raw[0] == 0x04
        {
            (SigningAlgorithm::ES256, raw)
        } else {
            return Err(REFUSAL);
        };
        Ok(PublicKeyPem {
            algorithm,
            raw: raw.to_vec(),
        })
    }
}

impl<'de> serde::Deserialize<'de> for PublicKeyPem {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<PublicKeyPem, D::Error> {
        let text = String::deserialize(d)?;
        PublicKeyPem::try_from(text).map_err(serde::de::Error::custom)
    }
}

/// One key of a worker issuer's `public_keys`: the public key, and the
/// `kid` a token it signed names in its header.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct WorkerPublicKey {
    /// The key's ID, unique within the issuer.
    pub kid: String,
    /// The public key, as PEM.
    pub pem: PublicKeyPem,
}

/// A worker issuer's private key: an Ed25519 or P-256 key as unencrypted
/// PEM PKCS #8, the form `openssl genpkey` writes. Its `Debug` shows only
/// the algorithm.
pub struct WorkerSigningKey {
    algorithm: SigningAlgorithm,
    key: EncodingKey,
}

impl std::fmt::Debug for WorkerSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerSigningKey")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl WorkerSigningKey {
    /// Reads the key. The PEM's contents are checked when it first signs.
    pub fn from_pem(text: &str) -> Result<WorkerSigningKey, MintError> {
        let der = pem_block(text, "PRIVATE KEY").ok_or(MintError::KeyFormat)?;
        let algorithm = match pkcs8_algorithm(&der) {
            Some(id) if id.starts_with(ED25519_ALGORITHM) => SigningAlgorithm::EdDSA,
            Some(id) if id.starts_with(P256_ALGORITHM) => SigningAlgorithm::ES256,
            _ => return Err(MintError::KeyFormat),
        };
        let key = match algorithm {
            SigningAlgorithm::EdDSA => EncodingKey::from_ed_der(&der),
            _ => EncodingKey::from_ec_der(&der),
        };
        Ok(WorkerSigningKey { algorithm, key })
    }

    /// The one algorithm the key signs with: `EdDSA` or `ES256`.
    pub fn algorithm(&self) -> SigningAlgorithm {
        self.algorithm
    }
}

/// What follows the version in a PKCS #8 `PrivateKeyInfo`: a SEQUENCE whose
/// first two elements are an INTEGER version of 0 or 1 and the
/// AlgorithmIdentifier (RFC 5958 section 2).
fn pkcs8_algorithm(der: &[u8]) -> Option<&[u8]> {
    let rest = der.strip_prefix(&[0x30])?;
    let rest = match rest.first()? {
        n if *n < 0x80 => &rest[1..],
        0x81 => rest.get(2..)?,
        0x82 => rest.get(3..)?,
        _ => return None,
    };
    rest.strip_prefix(&[0x02, 0x01, 0x00])
        .or_else(|| rest.strip_prefix(&[0x02, 0x01, 0x01]))
}

/// Why a worker token was not minted. It names no value of the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MintError {
    /// The issuer is not a worker issuer.
    #[error("the issuer is not a worker issuer: its entry has no `worker = true`")]
    NotWorkerIssuer,
    /// The signing key is not an Ed25519 or P-256 private key in unencrypted
    /// PEM PKCS #8.
    #[error(
        "the signing key is not an Ed25519 or P-256 private key in unencrypted PEM PKCS #8, \
         `-----BEGIN PRIVATE KEY-----`"
    )]
    KeyFormat,
    /// The signing key's algorithm is not that of the issuer's key under the
    /// `kid`.
    #[error("the signing key's algorithm is not that of the issuer's key under the `kid`")]
    KeyAlgorithm,
    /// No `kid` was given, and the issuer lists more than one key.
    #[error("the issuer lists more than one key: name the `kid` to sign under")]
    KidNeeded,
    /// The issuer lists no key under the `kid`.
    #[error("the issuer lists no key under that `kid`")]
    UnknownKid,
    /// The signing key is not the private half of the issuer's key under the
    /// `kid`.
    #[error("the signing key is not the private half of the issuer's key under the `kid`")]
    KeyMismatch,
    /// The lifetime is under 1 second, or over [`MAX_WORKER_TOKEN_SECONDS`]
    /// once its fraction of a second is dropped. The token is valid for the
    /// lifetime's whole seconds.
    #[error(
        "a worker token is valid for at least 1 second and at most {MAX_WORKER_TOKEN_SECONDS} seconds"
    )]
    Lifetime,
    /// Signing the token failed, the system clock reads a time before the
    /// Unix epoch, or the check of the signed token against the issuer's
    /// key under the `kid` could not run. A check that runs and fails is
    /// [`KeyMismatch`](Self::KeyMismatch).
    #[error("the signing key cannot sign")]
    Sign,
}

/// A worker token for `tenant` and `scope`, signed with `key`, valid for
/// `lifetime` from now, as `issuer` requires it: its `iss`, its first
/// audience, its `typ`, the `kid` of its key, the role [`WORKER_ROLE`] and
/// the Tenant at its `tenant_claim`.
///
/// `kid` names the issuer's key that `key` is the private half of. It may
/// be left out when the issuer lists one key, and must be given during a
/// rotation, when it lists two. The token is checked against that public
/// key before it is returned, so a signing key that is not its private half
/// is [`MintError::KeyMismatch`].
pub fn mint_worker_token(
    issuer: &IssuerConfig,
    key: &WorkerSigningKey,
    kid: Option<&str>,
    tenant: TenantId,
    scope: &Scope,
    lifetime: Duration,
) -> Result<String, MintError> {
    if !issuer.worker {
        return Err(MintError::NotWorkerIssuer);
    }
    let public = match (kid, issuer.public_keys.as_slice()) {
        (Some(kid), keys) => keys
            .iter()
            .find(|k| k.kid == kid)
            .ok_or(MintError::UnknownKid)?,
        (None, [only]) => only,
        (None, _) => return Err(MintError::KidNeeded),
    };
    if public.pem.algorithm() != key.algorithm {
        return Err(MintError::KeyAlgorithm);
    }
    let seconds = lifetime.as_secs();
    if seconds == 0 || seconds > MAX_WORKER_TOKEN_SECONDS {
        return Err(MintError::Lifetime);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| MintError::Sign)?
        .as_secs();
    let mut claims = Map::new();
    claims.insert("iss".into(), Value::String(issuer.iss.clone()));
    claims.insert("aud".into(), Value::String(issuer.audiences[0].clone()));
    claims.insert("iat".into(), Value::from(now));
    claims.insert("exp".into(), Value::from(now + seconds));
    claims.insert("role".into(), Value::String(WORKER_ROLE.into()));
    let mut app_metadata = Map::new();
    app_metadata.insert("scopes".into(), serde_json::json!([scope.as_str()]));
    claims.insert("app_metadata".into(), Value::Object(app_metadata));
    put(
        &mut claims,
        &issuer.tenant_claim,
        Value::String(tenant.0.to_string()),
    );

    let mut header = Header::new(key.algorithm.jwt());
    header.typ = issuer.typ.clone();
    header.kid = Some(public.kid.clone());
    let token = jsonwebtoken::encode(&header, &claims, &key.key).map_err(|_| MintError::Sign)?;
    let (message, signature) = token.rsplit_once('.').ok_or(MintError::Sign)?;
    let verifies = jsonwebtoken::crypto::verify(
        signature,
        message.as_bytes(),
        &public.pem.decoding_key(),
        key.algorithm.jwt(),
    )
    .map_err(|_| MintError::Sign)?;
    if !verifies {
        return Err(MintError::KeyMismatch);
    }
    Ok(token)
}

/// Sets `value` at the dotted `path` in `claims`, making the objects on the
/// way. A key on the way that holds no object is replaced by one.
fn put(claims: &mut Map<String, Value>, path: &str, value: Value) {
    let mut keys = path.split('.').peekable();
    let mut place = claims;
    while let Some(key) = keys.next() {
        if keys.peek().is_none() {
            place.insert(key.to_owned(), value);
            return;
        }
        let next = place
            .entry(key.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !next.is_object() {
            *next = Value::Object(Map::new());
        }
        place = next.as_object_mut().expect("it was made an object");
    }
}
