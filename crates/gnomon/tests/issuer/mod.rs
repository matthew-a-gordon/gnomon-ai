//! A token issuer for tests: signing keys, the tokens they sign, and a local
//! HTTP server that serves a JWKS. Nothing here needs a database, a network
//! or a key outside the process.
//!
//! The conformance runner and `jwt.rs` share it. Each test crate includes it
//! with `mod issuer;`, so an item one of them does not use is not an error.
#![allow(dead_code)]
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ECDSA_P384_SHA384, PKCS_ED25519, RsaKeySize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A signing key with the JWK that publishes its public half.
pub struct SigningKey {
    pub kid: String,
    pub alg: Algorithm,
    encoding: EncodingKey,
    /// The public key as the JWKS carries it, `kid` and `alg` included.
    pub jwk: Value,
    /// The bytes of the public key, which an attacker who reads the JWKS
    /// has. An algorithm confusion attack signs with these as a secret.
    pub public_bytes: Vec<u8>,
}

impl SigningKey {
    pub fn es256(kid: &str) -> SigningKey {
        let pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let raw = pair.public_key_raw().to_vec();
        let jwk = json!({
            "kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": kid,
            "x": B64.encode(&raw[1..33]), "y": B64.encode(&raw[33..65]),
        });
        SigningKey {
            kid: kid.into(),
            alg: Algorithm::ES256,
            encoding: EncodingKey::from_ec_der(&pair.serialize_der()),
            jwk,
            public_bytes: raw,
        }
    }

    pub fn es384(kid: &str) -> SigningKey {
        let pair = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384).unwrap();
        let raw = pair.public_key_raw().to_vec();
        let jwk = json!({
            "kty": "EC", "crv": "P-384", "alg": "ES384", "kid": kid,
            "x": B64.encode(&raw[1..49]), "y": B64.encode(&raw[49..97]),
        });
        SigningKey {
            kid: kid.into(),
            alg: Algorithm::ES384,
            encoding: EncodingKey::from_ec_der(&pair.serialize_der()),
            jwk,
            public_bytes: raw,
        }
    }

    pub fn eddsa(kid: &str) -> SigningKey {
        let pair = KeyPair::generate_for(&PKCS_ED25519).unwrap();
        let raw = pair.public_key_raw().to_vec();
        let jwk = json!({
            "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "kid": kid, "x": B64.encode(&raw),
        });
        SigningKey {
            kid: kid.into(),
            alg: Algorithm::EdDSA,
            encoding: EncodingKey::from_ed_der(&pair.serialize_der()),
            jwk,
            public_bytes: raw,
        }
    }

    /// An RSA key, whose JWK names no `alg` unless `jwk_alg` gives one.
    pub fn rsa(kid: &str, alg: Algorithm, jwk_alg: Option<&str>) -> SigningKey {
        let pair = KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, RsaKeySize::_2048).unwrap();
        let (n, e) = rsa_components(pair.public_key_raw());
        let mut jwk = json!({"kty": "RSA", "kid": kid, "n": B64.encode(n), "e": B64.encode(e)});
        if let Some(a) = jwk_alg {
            jwk["alg"] = json!(a);
        }
        SigningKey {
            kid: kid.into(),
            alg,
            encoding: EncodingKey::from_rsa_der(&pkcs1_from_pkcs8(&pair.serialize_der())),
            jwk,
            public_bytes: pair.public_key_raw().to_vec(),
        }
    }

    /// A token with the usual header: this key's `alg` and `kid`, and `typ`
    /// `JWT`.
    pub fn sign(&self, claims: &Value) -> String {
        self.sign_with(&self.header(), claims)
    }

    pub fn header(&self) -> Header {
        let mut header = Header::new(self.alg);
        header.kid = Some(self.kid.clone());
        header.typ = Some("JWT".into());
        header
    }

    pub fn sign_with(&self, header: &Header, claims: &Value) -> String {
        jsonwebtoken::encode(header, claims, &self.encoding).unwrap()
    }
}

/// The `RSAPrivateKey` (PKCS #1) inside a PKCS #8 private key, which is the
/// form jsonwebtoken's `from_rsa_der` takes.
fn pkcs1_from_pkcs8(der: &[u8]) -> Vec<u8> {
    /// The tag, the body and the rest of the first element of `der`.
    fn element(der: &[u8]) -> (u8, &[u8], &[u8]) {
        let (len, used) = match der[1] {
            n if n < 0x80 => (n as usize, 2),
            n => {
                let width = (n & 0x7f) as usize;
                let len = der[2..2 + width]
                    .iter()
                    .fold(0, |a, b| (a << 8) | *b as usize);
                (len, 2 + width)
            }
        };
        (der[0], &der[used..used + len], &der[used + len..])
    }
    let (tag, body, _) = element(der);
    assert_eq!(tag, 0x30);
    let (_, _, rest) = element(body); // the version
    let (_, _, rest) = element(rest); // the algorithm
    let (tag, key, _) = element(rest);
    assert_eq!(tag, 0x04);
    key.to_vec()
}

/// `n` and `e` of a DER `RSAPublicKey`, which is a sequence of two integers.
fn rsa_components(der: &[u8]) -> (Vec<u8>, Vec<u8>) {
    fn length(der: &[u8]) -> (usize, usize) {
        match der[0] {
            n if n < 0x80 => (n as usize, 1),
            n => {
                let width = (n & 0x7f) as usize;
                let len = der[1..=width].iter().fold(0, |a, b| (a << 8) | *b as usize);
                (len, 1 + width)
            }
        }
    }
    fn integer(der: &[u8]) -> (Vec<u8>, &[u8]) {
        assert_eq!(der[0], 0x02);
        let (len, used) = length(&der[1..]);
        let body = &der[1 + used..1 + used + len];
        let body = if body[0] == 0 { &body[1..] } else { body };
        (body.to_vec(), &der[1 + used + len..])
    }
    assert_eq!(der[0], 0x30);
    let (_, used) = length(&der[1..]);
    let (n, rest) = integer(&der[1 + used..]);
    let (e, _) = integer(rest);
    (n, e)
}

/// A token whose parts the caller writes, so the header and the signature
/// need not be ones an honest library would make.
pub fn forge(header: &Value, claims: &Value, signature: &str) -> String {
    format!(
        "{}.{}.{signature}",
        B64.encode(header.to_string()),
        B64.encode(claims.to_string())
    )
}

/// A token signed with HMAC-SHA256 under `secret`, with `header`'s `alg`
/// set to HS256 and its `kid` as the caller wrote it.
pub fn hs256(secret: &[u8], kid: Option<&str>, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::HS256);
    header.kid = kid.map(str::to_owned);
    header.typ = Some("JWT".into());
    jsonwebtoken::encode(&header, claims, &EncodingKey::from_secret(secret).unwrap()).unwrap()
}

/// Seconds since the Unix epoch, plus `offset`.
pub fn at(offset: i64) -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    now + offset
}

/// Claims of an access token for a user in a Tenant, valid for an hour.
pub fn claims(iss: &str, aud: &str, tenant: &str, scopes: &[&str]) -> Value {
    json!({
        "iss": iss,
        "aud": aud,
        "sub": "5b0a9c1e-0000-4000-8000-000000000001",
        "role": "authenticated",
        "iat": at(0),
        "exp": at(3600),
        "app_metadata": {"tenant_id": tenant, "scopes": scopes},
        "user_metadata": {"nickname": "someone"},
    })
}

struct Served {
    body: Vec<u8>,
    status: u16,
    location: Option<String>,
    hits: usize,
}

/// A local HTTP server that serves one JWKS and counts how often it was
/// asked for. It answers every request with the current body, whatever the
/// path.
pub struct JwksServer {
    pub url: String,
    state: Arc<Mutex<Served>>,
}

impl JwksServer {
    pub async fn start(keys: &[&SigningKey]) -> JwksServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/jwks.json", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(Served {
            body: Vec::new(),
            status: 200,
            location: None,
            hits: 0,
        }));
        let server = JwksServer {
            url,
            state: state.clone(),
        };
        server.serve_keys(keys);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let state = state.clone();
                tokio::spawn(async move {
                    let mut seen = Vec::new();
                    let mut buffer = [0u8; 1024];
                    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => seen.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let (status, location, body) = {
                        let mut served = state.lock().unwrap();
                        served.hits += 1;
                        (served.status, served.location.clone(), served.body.clone())
                    };
                    let mut head = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                        body.len()
                    );
                    if let Some(location) = location {
                        head.push_str(&format!("location: {location}\r\n"));
                    }
                    head.push_str("\r\n");
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        server
    }

    /// Serves exactly these keys from now on: a rotation.
    pub fn serve_keys(&self, keys: &[&SigningKey]) {
        let jwks = json!({"keys": keys.iter().map(|k| k.jwk.clone()).collect::<Vec<_>>()});
        self.serve_body(jwks.to_string().into_bytes());
    }

    /// Serves these JWK objects as they are.
    pub fn serve_jwks(&self, jwks: Vec<Value>) {
        self.serve_body(json!({"keys": jwks}).to_string().into_bytes());
    }

    pub fn serve_body(&self, body: Vec<u8>) {
        let mut served = self.state.lock().unwrap();
        served.body = body;
        served.status = 200;
        served.location = None;
    }

    /// Answers with this status and an empty body from now on.
    pub fn fail_with(&self, status: u16) {
        let mut served = self.state.lock().unwrap();
        served.body = Vec::new();
        served.status = status;
        served.location = None;
    }

    pub fn redirect_to(&self, location: &str) {
        let mut served = self.state.lock().unwrap();
        served.body = Vec::new();
        served.status = 302;
        served.location = Some(location.into());
    }

    /// How many requests the server has answered.
    pub fn hits(&self) -> usize {
        self.state.lock().unwrap().hits
    }
}

/// The issuer that a conformance runner's verifier trusts: two ES256 keys,
/// of which the JWKS publishes the first until [`TestIssuer::rotate`] and the
/// second after it, and the verifier built from a configuration entry for it.
pub struct TestIssuer {
    pub iss: String,
    pub audience: String,
    /// The `aud` of a token issued for the MCP server.
    pub mcp_audience: String,
    /// The `[[issuers]]` entry for this issuer, as JSON, for a runner that
    /// builds its own verifier or writes a configuration file.
    pub entry: Value,
    /// The worker issuer's key, whose tokens the queue routes accept.
    pub worker: WorkerKey,
    /// The verifier of both issuers' tokens.
    pub verifier: gnomon::auth::Verifier,
    server: JwksServer,
    first: SigningKey,
    second: SigningKey,
    rotated: std::sync::atomic::AtomicBool,
}

impl TestIssuer {
    pub async fn start() -> TestIssuer {
        let first = SigningKey::es256("key-1");
        let second = SigningKey::es256("key-2");
        let server = JwksServer::start(&[&first]).await;
        let (iss, audience) = ("https://issuer.test/auth/v1", "authenticated");
        let mcp_audience = "https://gnomon.test/mcp";
        let entry = json!({
            "iss": iss,
            "jwks_url": server.url,
            "audiences": [audience],
            "mcp_audience": mcp_audience,
            "algorithms": ["ES256"],
            // A rotation takes effect on the next token that needs it.
            "jwks_refresh_cooldown_seconds": 0,
        });
        let worker = WorkerKey::eddsa();
        let issuers: Vec<gnomon::auth::IssuerConfig> =
            serde_json::from_value(json!([entry.clone(), worker.entry()])).unwrap();
        TestIssuer {
            iss: iss.into(),
            audience: audience.into(),
            mcp_audience: mcp_audience.into(),
            entry,
            worker,
            verifier: gnomon::auth::Verifier::with_env(&issuers, |_| None).unwrap(),
            server,
            first,
            second,
            rotated: false.into(),
        }
    }

    /// The `[[issuers]]` entries of the user issuer and the worker issuer,
    /// as JSON.
    pub fn entries(&self) -> Value {
        json!([self.entry.clone(), self.worker.entry()])
    }

    /// The server that publishes the issuer's JWKS, for a test that breaks
    /// it.
    pub fn keys(&self) -> &JwksServer {
        &self.server
    }

    /// From now on the JWKS publishes the second key and not the first.
    pub fn rotate(&self) {
        self.server.serve_keys(&[&self.second]);
        self.rotated
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// A token for `claims` as they are, signed with the key the JWKS
    /// publishes now.
    pub fn sign(&self, claims: &Value) -> String {
        if self.rotated.load(std::sync::atomic::Ordering::SeqCst) {
            self.second.sign(claims)
        } else {
            self.first.sign(claims)
        }
    }

    /// A token of one of the kinds the conformance format lists
    /// (`crates/gnomon-conformance/src/lib.rs`), for a user in `tenant` with
    /// `scopes`.
    pub fn token(&self, kind: &str, tenant: &str, scopes: &[String]) -> String {
        self.token_for(&self.audience, kind, tenant, scopes)
    }

    /// A token of `kind` as [`TestIssuer::token`] makes it, but issued for
    /// the MCP server: its `aud` is the entry's `mcp_audience`.
    pub fn mcp_token(&self, kind: &str, tenant: &str, scopes: &[String]) -> String {
        self.token_for(&self.mcp_audience, kind, tenant, scopes)
    }

    fn token_for(&self, audience: &str, kind: &str, tenant: &str, scopes: &[String]) -> String {
        let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
        let claims = claims(&self.iss, audience, tenant, &scopes);
        let current = if self.rotated.load(std::sync::atomic::Ordering::SeqCst) {
            &self.second
        } else {
            &self.first
        };
        match kind {
            "valid" => current.sign(&claims),
            "retired_key" => self.first.sign(&claims),
            "rotated_key" => self.second.sign(&claims),
            "expired" => {
                let mut claims = claims;
                claims["exp"] = json!(at(-3600));
                current.sign(&claims)
            }
            "wrong_audience" => {
                let mut claims = claims;
                claims["aud"] = json!("another-service");
                current.sign(&claims)
            }
            "unknown_issuer" => {
                let mut claims = claims;
                claims["iss"] = json!("https://elsewhere.test/auth/v1");
                current.sign(&claims)
            }
            "alg_none" => forge(
                &json!({"alg": "none", "typ": "JWT", "kid": current.kid}),
                &claims,
                "",
            ),
            "signed_with_public_key" => hs256(&current.public_bytes, Some(&current.kid), &claims),
            "user_with_worker_role" => {
                let mut claims = claims;
                claims["role"] = json!("gnomon_worker");
                current.sign(&claims)
            }
            worker if worker.starts_with("worker") => {
                self.worker_token(worker, tenant, scopes.first().copied().unwrap_or(""))
            }
            other => panic!("the conformance format has no token kind {other}"),
        }
    }

    /// A worker token of one of the `worker` kinds of the conformance
    /// format, for `tenant` and `scope`.
    pub fn worker_token(&self, kind: &str, tenant: &str, scope: &str) -> String {
        let mut claims = worker_claims(tenant, scope);
        let header = self.worker.header();
        match kind {
            "worker" => {}
            "worker_expired" => claims["exp"] = json!(at(-3600)),
            "worker_too_long" => claims["exp"] = json!(at(24 * 3600)),
            "worker_without_role" => claims["role"] = json!("authenticated"),
            "worker_without_tenant" => {
                claims["app_metadata"]
                    .as_object_mut()
                    .unwrap()
                    .remove("tenant_id");
            }
            "worker_wrong_type" => {
                let mut header = header;
                header.typ = Some("JWT".into());
                return self.worker.sign_with(&header, &claims);
            }
            "worker_signed_by_user_key" => return self.sign(&claims),
            other => panic!("the conformance format has no token kind {other}"),
        }
        self.worker.sign_with(&header, &claims)
    }
}

/// The `iss` of the test worker issuer.
pub const WORKER_ISS: &str = "https://gnomon.test/worker";
/// The audience of the queue routes, which the test worker issuer's tokens
/// name.
pub const WORKER_AUDIENCE: &str = "gnomon-queue";
/// The `typ` of the test worker issuer's tokens.
pub const WORKER_TYP: &str = "gnomon-worker+jwt";

/// A worker issuer's key pair as a deployment holds it: the private key as
/// PEM PKCS #8, which `gnomon token mint-worker` reads, and the public key
/// as PEM, which the configuration lists under its `kid`.
pub struct WorkerKey {
    pub alg: Algorithm,
    pub kid: String,
    pub private_pem: String,
    pub public_pem: String,
    encoding: EncodingKey,
}

/// The `kid` of a test worker key unless it is given another.
pub const WORKER_KID: &str = "worker-1";

impl WorkerKey {
    pub fn eddsa() -> WorkerKey {
        let pair = KeyPair::generate_for(&PKCS_ED25519).unwrap();
        WorkerKey {
            alg: Algorithm::EdDSA,
            kid: WORKER_KID.into(),
            private_pem: pair.serialize_pem(),
            public_pem: pair.public_key_pem(),
            encoding: EncodingKey::from_ed_der(&pair.serialize_der()),
        }
    }

    pub fn es256() -> WorkerKey {
        let pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        WorkerKey {
            alg: Algorithm::ES256,
            kid: WORKER_KID.into(),
            private_pem: pair.serialize_pem(),
            public_pem: pair.public_key_pem(),
            encoding: EncodingKey::from_ec_der(&pair.serialize_der()),
        }
    }

    /// The same key, listed under `kid`.
    pub fn with_kid(mut self, kid: &str) -> WorkerKey {
        self.kid = kid.into();
        self
    }

    /// The header a worker token has: this key's `alg` and `kid`, and the
    /// worker `typ`.
    pub fn header(&self) -> Header {
        let mut header = Header::new(self.alg);
        header.typ = Some(WORKER_TYP.into());
        header.kid = Some(self.kid.clone());
        header
    }

    pub fn sign_with(&self, header: &Header, claims: &Value) -> String {
        jsonwebtoken::encode(header, claims, &self.encoding).unwrap()
    }

    /// This key's item in a worker issuer's `public_keys`.
    pub fn listed(&self) -> Value {
        json!({"kid": self.kid, "pem": self.public_pem})
    }

    /// The `[[issuers]]` entry of a worker issuer with this key.
    pub fn entry(&self) -> Value {
        WorkerKey::entry_for(&[self])
    }

    /// The `[[issuers]]` entry of a worker issuer that lists `keys`, as one
    /// does during a key rotation.
    pub fn entry_for(keys: &[&WorkerKey]) -> Value {
        let mut algorithms: Vec<&str> = keys
            .iter()
            .map(|key| match key.alg {
                Algorithm::EdDSA => "EdDSA",
                _ => "ES256",
            })
            .collect();
        algorithms.sort();
        algorithms.dedup();
        let listed: Vec<Value> = keys.iter().map(|key| key.listed()).collect();
        json!({
            "iss": WORKER_ISS,
            "worker": true,
            "public_keys": listed,
            "audiences": [WORKER_AUDIENCE],
            "algorithms": algorithms,
            "typ": WORKER_TYP,
        })
    }
}

/// The `[[issuers]]` tables of `entries`, in TOML, for a configuration
/// file. A JSON string or number is TOML as it is, and an object is written
/// as an inline table.
pub fn issuers_toml(entries: &[Value]) -> String {
    fn value(v: &Value) -> String {
        match v {
            Value::Object(map) => {
                let pairs: Vec<String> = map
                    .iter()
                    .map(|(k, v)| format!("{k} = {}", value(v)))
                    .collect();
                format!("{{ {} }}", pairs.join(", "))
            }
            Value::Array(items) => {
                let items: Vec<String> = items.iter().map(value).collect();
                format!("[{}]", items.join(", "))
            }
            other => other.to_string(),
        }
    }
    entries
        .iter()
        .map(|entry| {
            let lines: Vec<String> = entry
                .as_object()
                .expect("an entry is an object")
                .iter()
                .map(|(k, v)| format!("{k} = {}", value(v)))
                .collect();
            format!("[[issuers]]\n{}\n\n", lines.join("\n"))
        })
        .collect()
}

/// Claims of a worker token for one Tenant and Scope, valid for 15 minutes,
/// in the shape `Store::as_worker` gives a worker's claims.
pub fn worker_claims(tenant: &str, scope: &str) -> Value {
    json!({
        "iss": WORKER_ISS,
        "aud": WORKER_AUDIENCE,
        "iat": at(0),
        "exp": at(900),
        "role": "gnomon_worker",
        "app_metadata": {"tenant_id": tenant, "scopes": [scope]},
    })
}
