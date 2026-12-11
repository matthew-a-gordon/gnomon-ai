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
/// or, while it holds none, a 503. While it hangs, a request is counted and
/// then gets no answer until the test lets it go.
struct Served {
    url: String,
    body: Arc<RwLock<Option<Vec<u8>>>>,
    hits: Arc<AtomicUsize>,
    hanging: tokio::sync::watch::Sender<bool>,
}

impl Served {
    async fn start(keys: Vec<Value>) -> Served {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let served = Served {
            url: format!("http://{}/jwks.json", listener.local_addr().unwrap()),
            body: Arc::new(RwLock::new(None)),
            hits: Arc::default(),
            hanging: tokio::sync::watch::Sender::new(false),
        };
        served.serve(keys);
        let (body, hits, hanging) = (
            served.body.clone(),
            served.hits.clone(),
            served.hanging.clone(),
        );
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (body, hits, mut hanging) = (body.clone(), hits.clone(), hanging.subscribe());
                // One task for each request, so one that hangs holds up no
                // other.
                tokio::spawn(async move {
                    let mut seen = Vec::new();
                    let mut buffer = [0u8; 1024];
                    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => seen.extend_from_slice(&buffer[..n]),
                        }
                    }
                    hits.fetch_add(1, Ordering::SeqCst);
                    let _ = hanging.wait_for(|hangs| !*hangs).await;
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
                });
            }
        });
        served
    }

    /// From now on, a request is counted and then waits, unanswered, until
    /// [`Served::answer`].
    fn hang(&self) {
        self.hanging.send_replace(true);
    }

    /// Answers every request that hangs, and each later one, with what the
    /// server now serves.
    fn answer(&self) {
        self.hanging.send_replace(false);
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
fn on_a_manual_clock(url: &str, ttl: Duration, cooldown: Duration) -> (Arc<Jwks>, Clock) {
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
    (Arc::new(jwks), clock)
}

/// Waits until no fetch runs, such as the one a lookup past the cache time
/// started in the background.
async fn settled(jwks: &Jwks) {
    drop(jwks.refreshing.lock().await);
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
    settled(&jwks).await;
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
    settled(&jwks).await;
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
    settled(&jwks).await;
    assert_eq!(
        server.hits(),
        2,
        "a set its cache time old is fetched again"
    );
}

/// Whether `lookup` finishes the first time it is polled, waiting for no
/// fetch or lock: its result if so.
fn at_once<T>(lookup: impl std::future::Future<Output = T>) -> Option<T> {
    let mut lookup = std::pin::pin!(lookup);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match lookup.as_mut().poll(&mut context) {
        std::task::Poll::Ready(result) => Some(result),
        std::task::Poll::Pending => None,
    }
}

/// Past its cache time and within `MAX_STALE`, a set that holds the token's
/// `kid` gives its key at once, though the refresh it starts hangs: a JWKS
/// host that does not answer stalls no request.
#[tokio::test]
async fn past_its_cache_time_a_cached_kid_is_verified_at_once_while_the_refresh_hangs() {
    let ttl = Duration::from_secs(600);
    let cooldown = Duration::from_secs(30);
    let server = Served::start(vec![ec("k1")]).await;
    let (jwks, clock) = on_a_manual_clock(&server.url, ttl, cooldown);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();
    assert_eq!(server.hits(), 1);

    server.hang();
    clock.advance(ttl);
    let key = at_once(jwks.key("k1", SigningAlgorithm::ES256));
    assert!(
        matches!(key, Some(Ok(_))),
        "a cached kid past the cache time waits for no fetch"
    );
}

/// Waits, for at most ten seconds, until `done` holds.
async fn until(done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the condition holds within ten seconds");
}

/// The refresh a lookup past the cache time starts is single-flight: while
/// its fetch hangs, the lookups that come meanwhile use the cached set and
/// start no task and no fetch of their own. Once it gets an answer, a later
/// lookup sees the new set without another fetch.
#[tokio::test]
async fn the_refresh_that_hangs_runs_once_and_a_later_lookup_sees_its_set() {
    let ttl = Duration::from_secs(600);
    let cooldown = Duration::from_secs(30);
    let server = Served::start(vec![ec("k1")]).await;
    let (jwks, clock) = on_a_manual_clock(&server.url, ttl, cooldown);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();

    server.hang();
    clock.advance(ttl);
    assert!(matches!(
        at_once(jwks.key("k1", SigningAlgorithm::ES256)),
        Some(Ok(_))
    ));
    until(|| server.hits() == 2).await;

    // Past the cooldown too, so only the refresh in flight keeps these
    // lookups from starting one each.
    clock.advance(cooldown);
    let tasks = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };
    let before = tasks();
    for _ in 0..100 {
        assert!(matches!(
            at_once(jwks.key("k1", SigningAlgorithm::ES256)),
            Some(Ok(_))
        ));
    }
    assert_eq!(tasks(), before, "a lookup starts no second refresh");

    server.serve(vec![ec("k1"), ec("k2")]);
    server.answer();
    settled(&jwks).await;
    assert!(
        matches!(
            at_once(jwks.key("k2", SigningAlgorithm::ES256)),
            Some(Ok(_))
        ),
        "the refreshed set holds the new kid"
    );
    assert_eq!(server.hits(), 2, "the refresh that hung ran once");
}

/// A `kid` the cached set lacks is not answered from it: the lookup waits
/// for a fetch, here the refresh in flight, and sees the set it brings. A
/// fetch is still at most one for each cooldown, so the next unknown `kid`
/// within it is refused with no fetch, and one after it fetches again.
#[tokio::test]
async fn an_unknown_kid_waits_for_a_fetch_within_the_cooldown() {
    let ttl = Duration::from_secs(600);
    let cooldown = Duration::from_secs(30);
    let server = Served::start(vec![ec("k1")]).await;
    let (jwks, clock) = on_a_manual_clock(&server.url, ttl, cooldown);
    jwks.key("k1", SigningAlgorithm::ES256).await.unwrap();

    server.hang();
    clock.advance(ttl);
    assert!(at_once(jwks.key("k1", SigningAlgorithm::ES256)).is_some());
    until(|| server.hits() == 2).await;

    let rotated = tokio::spawn({
        let jwks = jwks.clone();
        async move { jwks.key("k2", SigningAlgorithm::ES256).await }
    });
    assert!(
        at_once(jwks.key("k2", SigningAlgorithm::ES256)).is_none(),
        "an unknown kid waits for the fetch"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !rotated.is_finished(),
        "a lookup of an unknown kid is still waiting while the fetch hangs"
    );

    server.serve(vec![ec("k1"), ec("k2")]);
    server.answer();
    assert!(
        rotated.await.unwrap().is_ok(),
        "the fetch brought the new kid"
    );
    assert_eq!(
        server.hits(),
        2,
        "the lookup waited for the fetch in flight"
    );

    assert_eq!(
        jwks.key("k3", SigningAlgorithm::ES256).await.err(),
        Some(AuthError::UnknownKey)
    );
    assert_eq!(server.hits(), 2, "no fetch within the cooldown");

    // With no refresh in flight, an unknown kid past the cooldown starts a
    // fetch of its own and waits for it.
    clock.advance(cooldown);
    assert_eq!(
        jwks.key("k3", SigningAlgorithm::ES256).await.err(),
        Some(AuthError::UnknownKey)
    );
    assert_eq!(server.hits(), 3, "a fetch once the cooldown has passed");
}
