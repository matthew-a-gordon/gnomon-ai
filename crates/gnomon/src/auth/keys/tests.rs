use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

fn ec(kid: &str) -> Value {
    // The point is not on the curve, which `from_jwk` does not check.
    json!({"kty": "EC", "crv": "P-256", "kid": kid, "x": "AAAA", "y": "AAAA"})
}

fn oct(kid: &str) -> Value {
    json!({"kty": "oct", "kid": kid, "alg": "HS256", "k": "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY"})
}

fn parse(keys: Vec<Value>, allowed: &[SigningAlgorithm]) -> KeySet {
    let body = json!({ "keys": keys }).to_string();
    KeySet::parse(body.as_bytes(), allowed).unwrap()
}

#[test]
fn an_oct_key_is_dropped_whatever_the_algorithms_are() {
    // `DecodingKey::from_jwk` would build an HMAC key from it.
    for allowed in [
        vec![SigningAlgorithm::ES256],
        vec![SigningAlgorithm::ES256, SigningAlgorithm::RS256],
        vec![SigningAlgorithm::HS256],
    ] {
        let set = parse(vec![oct("shared"), ec("k1")], &allowed);
        assert!(!set.keys.contains_key("shared"), "{allowed:?}");
        assert!(set.get("shared", SigningAlgorithm::HS256).is_none());
        assert_eq!(
            set.len(),
            usize::from(allowed.contains(&SigningAlgorithm::ES256)),
            "{allowed:?}"
        );
    }
}

#[test]
fn only_the_key_types_the_algorithms_use_are_kept() {
    let rsa = json!({"kty": "RSA", "kid": "rsa", "n": "AQAB", "e": "AQAB"});
    let okp = json!({"kty": "OKP", "crv": "Ed25519", "kid": "okp", "x": "AAAA"});
    let p384 = json!({"kty": "EC", "crv": "P-384", "kid": "p384", "x": "AAAA", "y": "AAAA"});
    let p521 = json!({"kty": "EC", "crv": "P-521", "kid": "p521", "x": "AAAA", "y": "AAAA"});
    let all = vec![ec("p256"), rsa, okp, p384, p521];

    let kept = |allowed: &[SigningAlgorithm]| {
        let set = parse(all.clone(), allowed);
        ["p256", "rsa", "okp", "p384", "p521"]
            .into_iter()
            .filter(|kid| set.keys.contains_key(*kid))
            .collect::<Vec<_>>()
    };
    assert_eq!(kept(&[SigningAlgorithm::ES256]), ["p256"]);
    assert_eq!(kept(&[SigningAlgorithm::ES384]), ["p384"]);
    assert_eq!(kept(&[SigningAlgorithm::EdDSA]), ["okp"]);
    assert_eq!(kept(&[SigningAlgorithm::PS512]), ["rsa"]);
    assert_eq!(
        kept(&[SigningAlgorithm::ES256, SigningAlgorithm::EdDSA]),
        ["p256", "okp"]
    );
}

#[test]
fn a_key_without_a_kid_is_dropped() {
    let mut nameless = ec("x");
    nameless.as_object_mut().unwrap().remove("kid");
    let set = parse(vec![nameless], &[SigningAlgorithm::ES256]);
    assert_eq!(set.len(), 0);
}

/// A JWKS on a local port whose answer the test sets: the body of a key set,
/// or, while it holds none, a 503.
struct Served {
    url: String,
    body: Arc<RwLock<Option<Vec<u8>>>>,
    hits: Arc<AtomicUsize>,
}

impl Served {
    async fn start(keys: Vec<Value>) -> Served {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let served = Served {
            url: format!("http://{}/jwks.json", listener.local_addr().unwrap()),
            body: Arc::new(RwLock::new(None)),
            hits: Arc::default(),
        };
        served.serve(keys);
        let (body, hits) = (served.body.clone(), served.hits.clone());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut seen = Vec::new();
                let mut buffer = [0u8; 1024];
                while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => seen.extend_from_slice(&buffer[..n]),
                    }
                }
                hits.fetch_add(1, Ordering::SeqCst);
                let answer = body.read().unwrap().clone();
                let (status, body) = match answer {
                    Some(body) => ("200 OK", body),
                    None => ("503 Service Unavailable", Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
                let _ = socket.shutdown().await;
            }
        });
        served
    }

    fn serve(&self, keys: Vec<Value>) {
        let body = json!({ "keys": keys }).to_string().into_bytes();
        *self.body.write().unwrap() = Some(body);
    }

    fn fail(&self) {
        *self.body.write().unwrap() = None;
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Clock {
    /// A clock that stands still until the test moves it.
    fn manual() -> Clock {
        Clock {
            manual: Some(Arc::new(RwLock::new(Instant::now()))),
        }
    }

    fn advance(&self, by: Duration) {
        let at = self.manual.as_ref().expect("a manual clock");
        *at.write().unwrap() += by;
    }
}

/// A cache of `url`'s set on a clock that only the test moves.
fn on_a_manual_clock(url: &str, ttl: Duration, cooldown: Duration) -> (Jwks, Clock) {
    let clock = Clock::manual();
    let http = crate::model::http::client_builder()
        .unwrap()
        .build()
        .unwrap();
    let jwks = Jwks {
        clock: clock.clone(),
        ..Jwks::new(
            url.to_owned(),
            vec![SigningAlgorithm::ES256],
            ttl,
            cooldown,
            http,
        )
    };
    (jwks, clock)
}

/// The cut-off of `MAX_STALE`: while the issuer's JWKS cannot be fetched,
/// the cached set is used for at most `MAX_STALE` past its cache time, so a
/// key the issuer withdrew during an outage is not trusted for ever.
#[tokio::test]
async fn a_set_that_cannot_be_refreshed_is_used_until_max_stale_past_its_cache_time() {
    let ttl = Duration::from_secs(600);
    let cooldown = Duration::from_secs(30);
    let second = Duration::from_secs(1);
    let server = Served::start(vec![ec("k1")]).await;
    let (jwks, clock) = on_a_manual_clock(&server.url, ttl, cooldown);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();
    assert_eq!(server.hits(), 1);

    // The issuer goes down. Up to `MAX_STALE` past the cache time, each
    // lookup tries a refresh, which fails, and the old set is used.
    server.fail();
    clock.advance(ttl + MAX_STALE - second);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();
    assert_eq!(server.hits(), 2, "a lookup past the cache time refreshes");

    // Past the cut-off the old set is not used, though no refresh is due
    // yet: the cooldown has not passed since the last one.
    clock.advance(second * 2);
    assert_eq!(
        jwks.key("k1", SigningAlgorithm::ES256).await.err(),
        Some(AuthError::KeysUnavailable)
    );
    assert_eq!(server.hits(), 2);

    // When the issuer is back, the next refresh loads the set again.
    server.serve(vec![ec("k1")]);
    clock.advance(cooldown);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();
    assert_eq!(server.hits(), 3);
}

/// The cut-off falls just after `MAX_STALE` past the cache time: at that
/// instant exactly the old set is still used, and a nanosecond later it is
/// not.
#[tokio::test]
async fn a_set_that_cannot_be_refreshed_is_used_at_max_stale_past_its_cache_time_exactly() {
    let ttl = Duration::from_secs(600);
    let cooldown = Duration::from_secs(30);
    let server = Served::start(vec![ec("k1")]).await;
    let (jwks, clock) = on_a_manual_clock(&server.url, ttl, cooldown);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();

    server.fail();
    clock.advance(ttl + MAX_STALE);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();
    assert_eq!(server.hits(), 2, "the lookup tried a refresh, which failed");

    clock.advance(Duration::from_nanos(1));
    assert_eq!(
        jwks.key("k1", SigningAlgorithm::ES256).await.err(),
        Some(AuthError::KeysUnavailable)
    );
}

/// A set is fresh while it is younger than its cache time: a nanosecond
/// before, a lookup uses it without a fetch, and at the cache time exactly
/// the lookup fetches it again.
#[tokio::test]
async fn a_set_is_fetched_again_at_its_cache_time_exactly() {
    let ttl = Duration::from_secs(600);
    let cooldown = Duration::from_secs(30);
    let server = Served::start(vec![ec("k1")]).await;
    let (jwks, clock) = on_a_manual_clock(&server.url, ttl, cooldown);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();
    assert_eq!(server.hits(), 1);

    clock.advance(ttl - Duration::from_nanos(1));
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();
    assert_eq!(
        server.hits(),
        1,
        "a set younger than its cache time is fresh"
    );

    clock.advance(Duration::from_nanos(1));
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();
    assert_eq!(
        server.hits(),
        2,
        "a set its cache time old is fetched again"
    );
}
