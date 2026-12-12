//! Seam 1 of the JWT verifier (#53, ADR-0018): `gnomon::auth::Verifier`
//! turns a token string into verified claims or a refusal, against a JWKS that
//! the test serves from a local port. Each refusal of RFC 8725 that the ADR
//! names has its own test, and each asserts the reason, so a token that fails
//! for some other reason does not pass for it. Nothing here needs a database.
//!
//! The conformance cases (`crates/gnomon-conformance/cases`) cover the same
//! refusals through the API's error codes, on every surface.

#![allow(clippy::unwrap_used)]

mod issuer;

use gnomon::TenantId;
use gnomon::auth::{AuthError, CLOCK_SKEW, IssuerConfig, Route, Verified, Verifier};
use gnomon::config::Config;
use issuer::{JwksServer, SigningKey, at, claims, forge, hs256};
use jsonwebtoken::{Algorithm, Header};
use serde_json::{Value, json};

const ISS: &str = "https://idp.test/auth/v1";
const AUD: &str = "authenticated";
const MCP_AUD: &str = "https://gnomon.test/mcp";
const TENANT: &str = "6f1d3a52-9c1e-4c0b-8f0e-2d5b7c9a1e44";
const SECRET: &str = "a shared secret of at least thirty-two bytes";

fn entry(url: &str, algorithms: &[&str]) -> Value {
    json!({
        "iss": ISS,
        "jwks_url": url,
        "audiences": [AUD],
        "mcp_audience": MCP_AUD,
        "algorithms": algorithms,
        // A rotation in a test takes effect at once.
        "jwks_refresh_cooldown_seconds": 0,
    })
}

fn config(entries: Vec<Value>) -> Result<Vec<IssuerConfig>, serde_json::Error> {
    serde_json::from_value(Value::Array(entries))
}

fn verifier(entries: Vec<Value>) -> Verifier {
    Verifier::with_env(&config(entries).unwrap(), |name| {
        (name == "TEST_HS_SECRET").then(|| SECRET.to_owned())
    })
    .unwrap()
}

fn access_token() -> Value {
    claims(ISS, AUD, TENANT, &["support", "sales"])
}

async fn verify(v: &Verifier, token: &str) -> Result<Verified, AuthError> {
    v.verify(token, Route::Api).await
}

/// A server that publishes `key`, and a verifier for the issuer that trusts
/// it.
async fn one_key(key: &SigningKey, algorithms: &[&str]) -> (JwksServer, Verifier) {
    let server = JwksServer::start(&[key]).await;
    let v = verifier(vec![entry(&server.url, algorithms)]);
    (server, v)
}

#[tokio::test]
async fn a_valid_token_verifies_and_its_claims_come_back_unchanged() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    let mut payload = access_token();
    payload["amr"] = json!([{"method": "password", "timestamp": 1}]);
    payload["is_anonymous"] = json!(false);

    let verified = verify(&v, &key.sign(&payload)).await.unwrap();

    assert_eq!(verified.issuer(), ISS);
    assert_eq!(&Value::Object(verified.claims().clone()), &payload);
    assert_eq!(Value::Object(verified.into_claims()), payload);
}

#[test]
fn a_verifiers_debug_lists_its_issuers_and_no_secret() {
    let issuers = config(vec![entry("http://127.0.0.1:1/jwks.json", &["ES256"]), {
        let mut shared = secret_entry(&["HS256"]);
        shared["iss"] = json!("https://shared.test/auth/v1");
        shared
    }])
    .unwrap();
    let v = Verifier::with_env(&issuers, |_| Some(SECRET.to_owned())).unwrap();
    let debug = format!("{v:?}");
    assert!(debug.starts_with("Verifier"), "{debug}");
    for issuer in &issuers {
        assert!(debug.contains(&format!("{:?}", issuer.iss)), "{debug}");
    }
    assert!(!debug.contains(SECRET), "{debug}");
}

#[tokio::test]
async fn ed25519_es384_and_rsa_keys_verify_for_the_algorithms_that_allow_them() {
    let ed = SigningKey::eddsa("ed");
    let p384 = SigningKey::es384("p384");
    let rs = SigningKey::rsa("rs", Algorithm::RS256, None);
    let ps = SigningKey::rsa("ps", Algorithm::PS256, None);
    let server = JwksServer::start(&[&ed, &p384, &rs, &ps]).await;
    let v = verifier(vec![entry(
        &server.url,
        &["EdDSA", "ES384", "RS256", "PS256"],
    )]);
    for key in [&ed, &p384, &rs, &ps] {
        verify(&v, &key.sign(&access_token()))
            .await
            .unwrap_or_else(|e| panic!("{} should verify: {e}", key.kid));
    }
}

#[tokio::test]
async fn an_rsa_key_whose_jwk_names_no_alg_verifies_each_rsa_algorithm_the_issuer_allows() {
    let rsa = SigningKey::rsa("rsa", Algorithm::RS256, None);
    let all = ["RS256", "RS384", "RS512", "PS256", "PS384", "PS512"];
    let (_server, v) = one_key(&rsa, &all).await;
    for alg in [
        Algorithm::RS256,
        Algorithm::RS384,
        Algorithm::RS512,
        Algorithm::PS256,
        Algorithm::PS384,
        Algorithm::PS512,
    ] {
        let mut header = rsa.header();
        header.alg = alg;
        verify(&v, &rsa.sign_with(&header, &access_token()))
            .await
            .unwrap_or_else(|e| panic!("{alg:?} should verify: {e}"));
    }
}

#[tokio::test]
async fn an_expired_token_is_refused_but_a_few_minutes_of_clock_skew_is_not() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    let skew = CLOCK_SKEW.as_secs() as i64;
    assert!(
        (60..=300).contains(&skew),
        "the skew is a few minutes: {skew}s"
    );

    let mut payload = access_token();
    payload["exp"] = json!(at(-(skew - 30)));
    verify(&v, &key.sign(&payload))
        .await
        .expect("inside the skew");

    payload["exp"] = json!(at(-(skew + 30)));
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::Expired
    );
    payload["exp"] = json!(at(-3600));
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::Expired
    );
}

#[tokio::test]
async fn a_token_with_no_expiry_is_refused() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    let mut payload = access_token();
    payload.as_object_mut().unwrap().remove("exp");
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::MissingClaim
    );
}

#[tokio::test]
async fn a_token_that_is_not_valid_yet_is_refused_beyond_the_skew() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    let skew = CLOCK_SKEW.as_secs() as i64;
    let mut payload = access_token();
    payload["nbf"] = json!(at(skew - 30));
    verify(&v, &key.sign(&payload))
        .await
        .expect("inside the skew");
    payload["nbf"] = json!(at(skew + 60));
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::NotYetValid
    );
}

#[tokio::test]
async fn a_wrong_or_missing_audience_is_refused() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;

    let mut payload = access_token();
    payload["aud"] = json!("someone-else");
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::Audience
    );
    payload["aud"] = json!(["someone-else", "another"]);
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::Audience
    );
    payload["aud"] = json!([AUD, "another"]);
    verify(&v, &key.sign(&payload))
        .await
        .expect("an array that names an accepted audience");
    payload.as_object_mut().unwrap().remove("aud");
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::MissingClaim
    );
}

#[tokio::test]
async fn the_api_and_mcp_accept_each_others_audience_in_neither_direction() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    let api = key.sign(&access_token());
    let mcp = key.sign(&claims(ISS, MCP_AUD, TENANT, &["support"]));

    v.verify(&api, Route::Api).await.unwrap();
    v.verify(&mcp, Route::Mcp).await.unwrap();
    assert_eq!(
        v.verify(&api, Route::Mcp).await.unwrap_err(),
        AuthError::Audience
    );
    assert_eq!(
        v.verify(&mcp, Route::Api).await.unwrap_err(),
        AuthError::Audience
    );
}

#[tokio::test]
async fn an_issuer_that_is_not_configured_is_refused_and_the_match_is_exact() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    for iss in [
        "https://evil.test/auth/v1",
        "https://idp.test/auth/v1/",
        "HTTPS://IDP.TEST/auth/v1",
        "",
    ] {
        let mut payload = access_token();
        payload["iss"] = json!(iss);
        assert_eq!(
            verify(&v, &key.sign(&payload)).await.unwrap_err(),
            AuthError::UnknownIssuer,
            "iss {iss:?}"
        );
    }
    let mut payload = access_token();
    payload.as_object_mut().unwrap().remove("iss");
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::UnknownIssuer
    );
    payload["iss"] = json!([ISS]);
    assert_eq!(
        verify(&v, &key.sign(&payload)).await.unwrap_err(),
        AuthError::UnknownIssuer
    );
}

#[tokio::test]
async fn alg_none_is_refused_however_it_is_spelled_and_whatever_the_signature() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    for alg in ["none", "None", "NONE", "nOnE", ""] {
        for signature in ["", "AAAA", "not base64 at all"] {
            let token = forge(
                &json!({"alg": alg, "typ": "JWT", "kid": "k1"}),
                &access_token(),
                signature,
            );
            assert_eq!(
                verify(&v, &token).await.unwrap_err(),
                AuthError::Algorithm,
                "alg {alg:?}, signature {signature:?}"
            );
        }
    }
    // With no signature part at all, the token is not a JWT.
    let token = forge(&json!({"alg": "none"}), &access_token(), "");
    let two_parts = token.trim_end_matches('.');
    assert_eq!(
        verify(&v, two_parts).await.unwrap_err(),
        AuthError::Malformed
    );
}

#[tokio::test]
async fn a_token_without_an_alg_or_with_an_algorithm_outside_the_list_is_refused() {
    let key = SigningKey::es256("k1");
    let ed = SigningKey::eddsa("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;

    let no_alg = forge(&json!({"typ": "JWT", "kid": "k1"}), &access_token(), "AAAA");
    assert_eq!(verify(&v, &no_alg).await.unwrap_err(), AuthError::Malformed);
    // A real, valid token of an algorithm the issuer did not list.
    assert_eq!(
        verify(&v, &ed.sign(&access_token())).await.unwrap_err(),
        AuthError::Algorithm
    );
    // Case matters: `es256` is not `ES256`.
    let lower = forge(
        &json!({"alg": "es256", "kid": "k1"}),
        &access_token(),
        "AAAA",
    );
    assert_eq!(verify(&v, &lower).await.unwrap_err(), AuthError::Algorithm);
}

#[tokio::test]
async fn an_asymmetric_keys_token_cannot_be_verified_with_a_shared_secret() {
    // The attack of RFC 8725 section 2.1: the attacker reads the public key
    // from the JWKS, and signs an HS256 token with its bytes as the secret.
    let ec = SigningKey::es256("ec");
    let rsa = SigningKey::rsa("rsa", Algorithm::RS256, None);
    let server = JwksServer::start(&[&ec, &rsa]).await;
    let v = verifier(vec![entry(&server.url, &["ES256", "RS256"])]);

    for key in [&ec, &rsa] {
        let forged = hs256(&key.public_bytes, Some(&key.kid), &access_token());
        assert_eq!(
            verify(&v, &forged).await.unwrap_err(),
            AuthError::Algorithm,
            "{}",
            key.kid
        );
        // The same with the key's JWK text as the secret.
        let forged = hs256(
            key.jwk.to_string().as_bytes(),
            Some(&key.kid),
            &access_token(),
        );
        assert_eq!(verify(&v, &forged).await.unwrap_err(), AuthError::Algorithm);
    }
}

#[tokio::test]
async fn an_hmac_key_in_a_jwks_is_dropped_and_its_token_is_refused() {
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    // The attacker cannot add a key to the issuer's JWKS, but a JWKS that
    // holds an `oct` key must not turn it into one the verifier uses.
    let secret = b"0123456789abcdef0123456789abcdef";
    server.serve_jwks(vec![
        key.jwk.clone(),
        json!({"kty": "oct", "kid": "shared", "alg": "HS256",
               "k": base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, secret)}),
    ]);
    let v = verifier(vec![entry(&server.url, &["ES256"])]);

    let forged = hs256(secret, Some("shared"), &access_token());
    assert_eq!(verify(&v, &forged).await.unwrap_err(), AuthError::Algorithm);
    // And the honest key still works from the same set.
    verify(&v, &key.sign(&access_token())).await.unwrap();
}

#[tokio::test]
async fn an_issuer_with_a_jwks_cannot_allow_hs256() {
    let err = config(vec![entry(
        "http://127.0.0.1:1/jwks.json",
        &["ES256", "HS256"],
    )])
    .map(|c| Verifier::with_env(&c, |_| None))
    .unwrap()
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("issuers[0]: HS256 is for an issuer with `hs256_secret_env`"),
        "{err}"
    );
}

fn secret_entry(algorithms: &[&str]) -> Value {
    json!({
        "iss": ISS,
        "hs256_secret_env": "TEST_HS_SECRET",
        "audiences": [AUD],
        "mcp_audience": MCP_AUD,
        "algorithms": algorithms,
    })
}

#[tokio::test]
async fn hs256_works_for_an_issuer_that_opts_in_and_only_with_its_secret() {
    let v = verifier(vec![secret_entry(&["HS256"])]);

    let verified = verify(&v, &hs256(SECRET.as_bytes(), None, &access_token()))
        .await
        .unwrap();
    assert_eq!(verified.issuer(), ISS);
    assert_eq!(
        verify(
            &v,
            &hs256(
                b"another secret of thirty-two bytes!!",
                None,
                &access_token()
            )
        )
        .await
        .unwrap_err(),
        AuthError::Signature
    );
    // The secret issuer allows no asymmetric algorithm, and no `none`.
    let ec = SigningKey::es256("k1");
    assert_eq!(
        verify(&v, &ec.sign(&access_token())).await.unwrap_err(),
        AuthError::Algorithm
    );
    let none = forge(&json!({"alg": "none"}), &access_token(), "");
    assert_eq!(verify(&v, &none).await.unwrap_err(), AuthError::Algorithm);
    // HS384 is not HS256.
    let mut header = Header::new(Algorithm::HS384);
    header.typ = Some("JWT".into());
    let hs384 = jsonwebtoken::encode(
        &header,
        &access_token(),
        &jsonwebtoken::EncodingKey::from_secret(SECRET.as_bytes()).unwrap(),
    )
    .unwrap();
    assert_eq!(verify(&v, &hs384).await.unwrap_err(), AuthError::Algorithm);
}

#[test]
fn a_secret_issuer_needs_its_variable_and_a_secret_of_at_least_32_bytes() {
    let issuers = config(vec![secret_entry(&["HS256"])]).unwrap();
    let unset = Verifier::with_env(&issuers, |_| None).unwrap_err();
    assert!(unset.to_string().contains("TEST_HS_SECRET"), "{unset}");
    let short = Verifier::with_env(&issuers, |_| Some("short secret".into())).unwrap_err();
    assert!(short.to_string().contains("shorter than 32"), "{short}");
    assert!(
        !short.to_string().contains("short secret"),
        "the secret is not repeated"
    );
    Verifier::with_env(&issuers, |_| Some("x".repeat(32))).unwrap();
}

#[tokio::test]
async fn a_key_is_used_only_for_its_own_key_type_and_the_algorithm_it_names() {
    let ec = SigningKey::es256("ec");
    // The JWK says RS256, so a PS256 token under the same RSA key is refused.
    let rs = SigningKey::rsa("rs", Algorithm::RS256, Some("RS256"));
    // This one names no algorithm, so only its key type limits it.
    let rs_plain = SigningKey::rsa("rs-plain", Algorithm::RS256, None);
    let server = JwksServer::start(&[&ec, &rs, &rs_plain]).await;
    let v = verifier(vec![entry(&server.url, &["ES256", "RS256", "PS256"])]);

    verify(&v, &rs.sign(&access_token())).await.unwrap();
    verify(&v, &rs_plain.sign(&access_token())).await.unwrap();

    let mut header = rs.header();
    header.alg = Algorithm::PS256;
    let ps = rs.sign_with(&header, &access_token());
    assert_eq!(verify(&v, &ps).await.unwrap_err(), AuthError::UnknownKey);

    // An ES256 token that names an RSA key's `kid` finds no ES256 key, with
    // or without an `alg` in the JWK.
    for kid in ["rs", "rs-plain"] {
        let mut header = ec.header();
        header.kid = Some(kid.into());
        let crossed = ec.sign_with(&header, &access_token());
        assert_eq!(
            verify(&v, &crossed).await.unwrap_err(),
            AuthError::UnknownKey,
            "{kid}"
        );
    }
}

#[tokio::test]
async fn a_missing_unknown_or_hostile_kid_finds_no_key() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;

    let mut header = key.header();
    header.kid = None;
    assert_eq!(
        verify(&v, &key.sign_with(&header, &access_token()))
            .await
            .unwrap_err(),
        AuthError::UnknownKey
    );
    for kid in [
        "k2",
        "K1",
        "k1 ",
        "' OR '1'='1",
        "../../etc/passwd",
        "k1\u{0}",
        &"k".repeat(5000),
    ] {
        let mut header = key.header();
        header.kid = Some(kid.to_owned());
        assert_eq!(
            verify(&v, &key.sign_with(&header, &access_token()))
                .await
                .unwrap_err(),
            AuthError::UnknownKey,
            "kid {:?}",
            &kid[..kid.len().min(20)]
        );
    }
}

#[tokio::test]
async fn a_tampered_token_or_one_from_another_key_with_the_same_kid_is_refused() {
    let key = SigningKey::es256("k1");
    let other = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;

    assert_eq!(
        verify(&v, &other.sign(&access_token())).await.unwrap_err(),
        AuthError::Signature
    );
    let token = key.sign(&access_token());
    let mut parts: Vec<&str> = token.split('.').collect();
    let mut changed = access_token();
    changed["app_metadata"]["tenant_id"] = json!("00000000-0000-4000-8000-000000000099");
    let payload = forge(&json!({}), &changed, "");
    parts[1] = payload.split('.').nth(1).unwrap();
    assert_eq!(
        verify(&v, &parts.join(".")).await.unwrap_err(),
        AuthError::Signature
    );
}

#[tokio::test]
async fn a_key_in_the_token_header_is_never_used() {
    let real = SigningKey::es256("k1");
    let attacker = SigningKey::es256("evil");
    let (_server, v) = one_key(&real, &["ES256"]).await;

    // The attacker's own key in `jwk`, and a `jku` pointing at the attacker.
    let mut header = attacker.header();
    header.jwk = serde_json::from_value(attacker.jwk.clone()).ok();
    header.jku = Some("https://evil.test/jwks.json".into());
    assert_eq!(
        verify(&v, &attacker.sign_with(&header, &access_token()))
            .await
            .unwrap_err(),
        AuthError::UnknownKey
    );
    // The attacker's signature under the real key's `kid`.
    header.kid = Some("k1".into());
    assert_eq!(
        verify(&v, &attacker.sign_with(&header, &access_token()))
            .await
            .unwrap_err(),
        AuthError::Signature
    );
}

#[tokio::test]
async fn a_token_that_requires_an_extension_is_refused() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    let mut header = key.header();
    header.extras.insert("crit", json!(["exp"]));
    assert_eq!(
        verify(&v, &key.sign_with(&header, &access_token()))
            .await
            .unwrap_err(),
        AuthError::Malformed
    );
}

#[tokio::test]
async fn a_token_that_is_not_a_jwt_is_malformed() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    let good = key.sign(&access_token());
    let big = format!("{good}.{}", "a".repeat(20_000));
    for token in [
        "",
        ".",
        "..",
        "a.b",
        "a.b.c.d",
        "not a token",
        "Bearer abc.def.ghi",
        "e30.e30.",
        "W10.e30.AAAA",
        "e30.W10.AAAA",
        &format!("{good}.extra"),
        &big,
    ] {
        assert_eq!(
            verify(&v, token).await.unwrap_err(),
            AuthError::Malformed,
            "{:?}",
            &token[..token.len().min(30)]
        );
    }
}

/// The longest token that is read: 16 KiB, as `auth/mod.rs` sets it. The
/// test states the number itself, so a change to the limit fails it.
const MAX_TOKEN_BYTES: usize = 16 * 1024;

/// A token of `key`'s that is otherwise valid and exactly `len` bytes long.
/// The base64 of the payload cannot have every length, so the `typ` header,
/// which the issuer does not check, takes up what the padding cannot.
fn token_of_length(key: &SigningKey, len: usize) -> String {
    for typ in ["JWT", "JWTx", "JWTxx"] {
        let mut header = key.header();
        header.typ = Some(typ.into());
        let mut payload = access_token();
        payload["padding"] = json!("");
        let shortest = key.sign_with(&header, &payload).len();
        // Each 3 bytes of padding add 4 characters of base64, so the search
        // starts a little short of the length that needs and walks up.
        for pad in (len.saturating_sub(shortest) * 3 / 4).saturating_sub(4)..len {
            payload["padding"] = json!("x".repeat(pad));
            let token = key.sign_with(&header, &payload);
            if token.len() == len {
                return token;
            }
            if token.len() > len {
                break;
            }
        }
    }
    panic!("no token of {len} bytes");
}

#[tokio::test]
async fn a_token_of_exactly_the_length_limit_is_read_and_one_byte_more_is_not() {
    let key = SigningKey::es256("k1");
    let (_server, v) = one_key(&key, &["ES256"]).await;
    verify(&v, &token_of_length(&key, MAX_TOKEN_BYTES))
        .await
        .unwrap();
    assert_eq!(
        verify(&v, &token_of_length(&key, MAX_TOKEN_BYTES + 1))
            .await
            .unwrap_err(),
        AuthError::Malformed
    );
}

#[tokio::test]
async fn the_typ_header_is_checked_when_the_issuer_names_one() {
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    let mut entry = entry(&server.url, &["ES256"]);
    entry["typ"] = json!("at+jwt");
    let v = verifier(vec![entry]);

    // `JWT` is not `at+jwt`.
    assert_eq!(
        verify(&v, &key.sign(&access_token())).await.unwrap_err(),
        AuthError::TokenType
    );
    let mut header = key.header();
    header.typ = None;
    assert_eq!(
        verify(&v, &key.sign_with(&header, &access_token()))
            .await
            .unwrap_err(),
        AuthError::TokenType
    );
    header.typ = Some("AT+JWT".into());
    verify(&v, &key.sign_with(&header, &access_token()))
        .await
        .expect("a media type is compared without regard to case");
}

#[tokio::test]
async fn a_token_signed_by_one_issuers_key_does_not_pass_as_another_issuers() {
    let ours = SigningKey::es256("k1");
    let theirs = SigningKey::es256("k1");
    let ours_server = JwksServer::start(&[&ours]).await;
    let theirs_server = JwksServer::start(&[&theirs]).await;
    let mut other = entry(&theirs_server.url, &["ES256"]);
    other["iss"] = json!("https://other.test/auth/v1");
    let v = verifier(vec![entry(&ours_server.url, &["ES256"]), other]);

    // Signed by our key, but claiming the other issuer's name.
    let mut payload = access_token();
    payload["iss"] = json!("https://other.test/auth/v1");
    assert_eq!(
        verify(&v, &ours.sign(&payload)).await.unwrap_err(),
        AuthError::Signature
    );
    verify(&v, &ours.sign(&access_token())).await.unwrap();
    verify(&v, &theirs.sign(&payload)).await.unwrap();
}

#[tokio::test]
async fn a_key_rotation_takes_effect_without_a_restart() {
    let old = SigningKey::es256("2026-01");
    let new = SigningKey::es256("2026-02");
    let (server, v) = one_key(&old, &["ES256"]).await;
    verify(&v, &old.sign(&access_token())).await.unwrap();

    // Before the rotation the new key is unknown.
    assert_eq!(
        verify(&v, &new.sign(&access_token())).await.unwrap_err(),
        AuthError::UnknownKey
    );

    // The issuer publishes both keys while tokens of the old key are still
    // out, then withdraws the old one.
    server.serve_keys(&[&old, &new]);
    verify(&v, &new.sign(&access_token())).await.unwrap();
    verify(&v, &old.sign(&access_token())).await.unwrap();

    server.serve_keys(&[&new]);
    // A cached key is used until the cache time ends or a lookup misses, so
    // the withdrawn key still verifies for now.
    verify(&v, &old.sign(&access_token())).await.unwrap();
    // A token of a key the cache lacks fetches the set again, and the
    // withdrawn key is refused from then on.
    let third = SigningKey::es256("2026-03");
    assert_eq!(
        verify(&v, &third.sign(&access_token())).await.unwrap_err(),
        AuthError::UnknownKey
    );
    assert_eq!(
        verify(&v, &old.sign(&access_token())).await.unwrap_err(),
        AuthError::UnknownKey
    );
    verify(&v, &new.sign(&access_token())).await.unwrap();
}

/// Past the cache time a cached key still verifies at once, and its lookup
/// refreshes the set on a task of its own (ADR-0030). A key the issuer
/// withdrew stops working once that refresh lands, though no token named an
/// unknown `kid`.
#[tokio::test]
async fn a_withdrawn_key_stops_working_once_the_refresh_after_the_cache_time_lands() {
    let old = SigningKey::es256("old");
    let new = SigningKey::es256("new");
    let server = JwksServer::start(&[&old]).await;
    let mut cached_not_at_all = entry(&server.url, &["ES256"]);
    cached_not_at_all["jwks_cache_seconds"] = json!(0);
    let v = verifier(vec![cached_not_at_all]);
    verify(&v, &old.sign(&access_token())).await.unwrap();

    server.serve_keys(&[&new]);

    verify(&v, &old.sign(&access_token()))
        .await
        .expect("the cached key verifies while its refresh runs");
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while verify(&v, &old.sign(&access_token())).await.is_ok() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the withdrawn key stops working once the refresh lands");
    assert_eq!(
        verify(&v, &old.sign(&access_token())).await.unwrap_err(),
        AuthError::UnknownKey
    );
}

#[tokio::test]
async fn the_longest_cache_time_the_configuration_takes_does_not_panic_a_lookup() {
    // A lookup that misses adds the grace period for a failed refresh to the
    // cache time, and a token with an invented `kid` must not make that sum
    // overflow.
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    let mut forever = entry(&server.url, &["ES256"]);
    forever["jwks_cache_seconds"] = json!(gnomon::auth::MAX_JWKS_CACHE_SECONDS);
    let v = verifier(vec![forever]);
    verify(&v, &key.sign(&access_token())).await.unwrap();

    let stranger = SigningKey::es256("never-published");
    assert_eq!(
        verify(&v, &stranger.sign(&access_token()))
            .await
            .unwrap_err(),
        AuthError::UnknownKey
    );
    verify(&v, &key.sign(&access_token())).await.unwrap();
}

#[tokio::test]
async fn unknown_kids_fetch_the_jwks_at_most_once_for_each_cooldown() {
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    let mut limited = entry(&server.url, &["ES256"]);
    limited["jwks_refresh_cooldown_seconds"] = json!(3600);
    let v = verifier(vec![limited]);
    verify(&v, &key.sign(&access_token())).await.unwrap();
    assert_eq!(server.hits(), 1, "the first lookup loads the set");

    let stranger = SigningKey::es256("never-published");
    for _ in 0..20 {
        assert_eq!(
            verify(&v, &stranger.sign(&access_token()))
                .await
                .unwrap_err(),
            AuthError::UnknownKey
        );
        verify(&v, &key.sign(&access_token())).await.unwrap();
    }
    assert_eq!(
        server.hits(),
        1,
        "invented `kid`s do not make the server fetch"
    );
}

#[tokio::test]
async fn concurrent_lookups_that_miss_make_one_fetch() {
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    let mut limited = entry(&server.url, &["ES256"]);
    limited["jwks_refresh_cooldown_seconds"] = json!(3600);
    let v = std::sync::Arc::new(verifier(vec![limited]));
    let token = key.sign(&access_token());

    let tasks: Vec<_> = (0..16)
        .map(|_| {
            let (v, token) = (v.clone(), token.clone());
            tokio::spawn(async move { v.verify(&token, Route::Api).await })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(server.hits(), 1);
}

#[tokio::test]
async fn lookups_that_wait_for_a_refresh_use_it_even_when_the_cooldown_allows_another() {
    // With no cooldown, only the check that another task fetched while this
    // one waited its turn stops each waiting lookup fetching again.
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    let v = std::sync::Arc::new(verifier(vec![entry(&server.url, &["ES256"])]));
    let token = key.sign(&access_token());

    let tasks: Vec<_> = (0..16)
        .map(|_| {
            let (v, token) = (v.clone(), token.clone());
            tokio::spawn(async move { v.verify(&token, Route::Api).await })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(server.hits(), 1);
}

#[tokio::test]
async fn a_jwks_that_cannot_be_fetched_is_unavailable_until_it_can() {
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    server.fail_with(503);
    let v = verifier(vec![entry(&server.url, &["ES256"])]);
    assert!(!v.is_loaded());

    assert_eq!(
        verify(&v, &key.sign(&access_token())).await.unwrap_err(),
        AuthError::KeysUnavailable
    );
    assert!(!v.is_loaded());

    server.serve_keys(&[&key]);
    verify(&v, &key.sign(&access_token())).await.unwrap();
    assert!(v.is_loaded());
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_keys_and_the_readiness() {
    let key = SigningKey::es256("k1");
    let (server, v) = one_key(&key, &["ES256"]).await;
    v.warm().await;
    assert!(v.is_loaded());

    server.fail_with(500);
    // A `kid` the set lacks makes a fetch, which fails. The keys stay.
    let stranger = SigningKey::es256("other");
    assert_eq!(
        verify(&v, &stranger.sign(&access_token()))
            .await
            .unwrap_err(),
        AuthError::UnknownKey
    );
    assert!(server.hits() >= 2);
    assert!(v.is_loaded());
    verify(&v, &key.sign(&access_token())).await.unwrap();
}

#[tokio::test]
async fn a_jwks_that_is_not_taken_is_not_used() {
    let key = SigningKey::es256("k1");

    // A redirect is not followed: the target would be another host's key set.
    let redirected = JwksServer::start(&[&key]).await;
    let target = JwksServer::start(&[&key]).await;
    redirected.redirect_to(&target.url);
    let v = verifier(vec![entry(&redirected.url, &["ES256"])]);
    assert_eq!(
        verify(&v, &key.sign(&access_token())).await.unwrap_err(),
        AuthError::KeysUnavailable
    );
    assert_eq!(target.hits(), 0);

    // A body over the size limit is not read.
    let big = JwksServer::start(&[&key]).await;
    let body = json!({"keys": [key.jwk.clone()], "padding": "x".repeat(2 * 1024 * 1024)});
    big.serve_body(body.to_string().into_bytes());
    let v = verifier(vec![entry(&big.url, &["ES256"])]);
    assert_eq!(
        verify(&v, &key.sign(&access_token())).await.unwrap_err(),
        AuthError::KeysUnavailable
    );

    // A set with no key this issuer can use is a failed fetch, not an empty
    // key set.
    let useless = JwksServer::start(&[&key]).await;
    useless.serve_jwks(vec![json!({"kty": "oct", "kid": "k1", "k": "AAAA"})]);
    let v = verifier(vec![entry(&useless.url, &["ES256"])]);
    assert_eq!(
        verify(&v, &key.sign(&access_token())).await.unwrap_err(),
        AuthError::KeysUnavailable
    );
    // And a set that stops being usable does not replace one that is.
    let rotating = JwksServer::start(&[&key]).await;
    let v = verifier(vec![entry(&rotating.url, &["ES256"])]);
    verify(&v, &key.sign(&access_token())).await.unwrap();
    rotating.serve_body(b"{\"keys\": []}".to_vec());
    let stranger = SigningKey::es256("other");
    assert_eq!(
        verify(&v, &stranger.sign(&access_token()))
            .await
            .unwrap_err(),
        AuthError::UnknownKey
    );
    verify(&v, &key.sign(&access_token())).await.unwrap();
}

/// The most bytes a JWKS response may have: 1 MiB, as `auth/keys.rs` sets it.
/// The test states the number itself, so a change to the limit fails it.
const MAX_JWKS_BYTES: usize = 1024 * 1024;

/// A JWKS body of exactly `len` bytes that publishes `key`.
fn jwks_of_length(key: &SigningKey, len: usize) -> Vec<u8> {
    let without = json!({"keys": [key.jwk.clone()], "padding": ""}).to_string();
    let body = json!({"keys": [key.jwk.clone()], "padding": "x".repeat(len - without.len())});
    let body = body.to_string().into_bytes();
    assert_eq!(body.len(), len);
    body
}

#[tokio::test]
async fn a_jwks_of_exactly_the_size_limit_is_read_and_one_byte_more_is_not() {
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    server.serve_body(jwks_of_length(&key, MAX_JWKS_BYTES));
    let v = verifier(vec![entry(&server.url, &["ES256"])]);
    verify(&v, &key.sign(&access_token())).await.unwrap();

    let server = JwksServer::start(&[&key]).await;
    server.serve_body(jwks_of_length(&key, MAX_JWKS_BYTES + 1));
    let v = verifier(vec![entry(&server.url, &["ES256"])]);
    assert_eq!(
        verify(&v, &key.sign(&access_token())).await.unwrap_err(),
        AuthError::KeysUnavailable
    );
}

#[tokio::test]
async fn a_key_set_is_read_key_by_key_so_one_bad_key_does_not_hide_the_rest() {
    let key = SigningKey::es256("k1");
    let server = JwksServer::start(&[&key]).await;
    server.serve_jwks(vec![
        json!({"kty": "EC", "crv": "P-256", "kid": "bad", "x": "!!", "y": "!!"}),
        json!({"kty": "FUTURE", "kid": "future"}),
        json!("not an object"),
        json!({"kty": "EC", "crv": "P-256", "use": "enc", "kid": "enc", "x": "AA", "y": "AA"}),
        key.jwk.clone(),
    ]);
    let v = verifier(vec![entry(&server.url, &["ES256"])]);
    verify(&v, &key.sign(&access_token())).await.unwrap();
}

#[tokio::test]
async fn two_keys_with_one_kid_name_neither() {
    let a = SigningKey::es256("same");
    let b = SigningKey::es256("same");
    let other = SigningKey::es256("other");
    let server = JwksServer::start(&[&a, &b, &other]).await;
    let v = verifier(vec![entry(&server.url, &["ES256"])]);
    assert_eq!(
        verify(&v, &a.sign(&access_token())).await.unwrap_err(),
        AuthError::UnknownKey
    );
    verify(&v, &other.sign(&access_token())).await.unwrap();
}

fn verified_with(claims: Value, entry: Value) -> Verified {
    // A verified token, for the tenant checks: sign, verify and keep the result.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let key = SigningKey::es256("k1");
        let server = JwksServer::start(&[&key]).await;
        let mut entry = entry;
        entry["jwks_url"] = json!(server.url);
        let v = verifier(vec![entry]);
        verify(&v, &key.sign(&claims)).await.unwrap()
    })
}

fn default_entry() -> Value {
    entry("http://127.0.0.1:1/unused", &["ES256"])
}

fn tenant(id: &str) -> Option<TenantId> {
    Some(TenantId(id.parse().unwrap()))
}

#[test]
fn a_named_tenant_must_be_the_one_the_token_carries() {
    let verified = verified_with(access_token(), default_entry());

    verified.check_tenant(tenant(TENANT)).unwrap();
    verified.check_tenant(None).unwrap();
    assert_eq!(
        verified
            .check_tenant(tenant("00000000-0000-4000-8000-000000000099"))
            .unwrap_err(),
        AuthError::TenantMismatch
    );
}

#[test]
fn a_call_runs_in_the_tenant_it_names_or_else_in_the_tokens() {
    let verified = verified_with(access_token(), default_entry());

    assert_eq!(verified.call_tenant(None).unwrap(), tenant(TENANT));
    assert_eq!(
        verified.call_tenant(tenant(TENANT)).unwrap(),
        tenant(TENANT)
    );
    assert_eq!(
        verified
            .call_tenant(tenant("00000000-0000-4000-8000-000000000099"))
            .unwrap_err(),
        AuthError::TenantMismatch
    );
}

#[test]
fn a_token_with_no_tenant_where_the_path_points_carries_none() {
    let other = "00000000-0000-4000-8000-000000000099";
    // The Tenant only in `user_metadata`, which the user can edit: not read.
    let mut payload = access_token();
    payload["app_metadata"]
        .as_object_mut()
        .unwrap()
        .remove("tenant_id");
    payload["user_metadata"] = json!({"tenant_id": other});
    let verified = verified_with(payload, default_entry());
    assert_eq!(
        verified.check_tenant(tenant(other)).unwrap_err(),
        AuthError::TenantMismatch
    );
    verified.check_tenant(None).unwrap();

    // A claim that is not a UUID, or not a string, is no Tenant.
    for bad in [json!("not-a-uuid"), json!(42), json!(null), json!([TENANT])] {
        let mut payload = access_token();
        payload["app_metadata"]["tenant_id"] = bad;
        let verified = verified_with(payload, default_entry());
        assert_eq!(
            verified.check_tenant(tenant(TENANT)).unwrap_err(),
            AuthError::TenantMismatch
        );
    }
}

#[test]
fn the_tenant_claim_path_is_the_issuers_to_set() {
    let mut entry = default_entry();
    entry["tenant_claim"] = json!("org.id");
    let mut payload = access_token();
    payload["org"] = json!({"id": TENANT});
    let verified = verified_with(payload.clone(), entry.clone());
    verified.check_tenant(tenant(TENANT)).unwrap();
    // The default path is no longer read: the token's `app_metadata` Tenant
    // is not the one at `org.id`.
    payload["org"] = json!({"id": "00000000-0000-4000-8000-000000000099"});
    let verified = verified_with(payload, entry);
    assert_eq!(
        verified.check_tenant(tenant(TENANT)).unwrap_err(),
        AuthError::TenantMismatch
    );
}

#[test]
fn a_tenant_path_into_user_metadata_is_refused_for_that_reason() {
    for path in [
        "user_metadata",
        "user_metadata.tenant_id",
        "user_metadata.org.id",
    ] {
        let mut entry = default_entry();
        entry["tenant_claim"] = json!(path);
        let err = Config::from_value(json!({"issuers": [entry]}), [])
            .err()
            .unwrap_or_else(|| panic!("{path} should be refused"));
        let reason = err.to_string();
        assert!(
            reason.contains("issuers[0]") && reason.contains("`user_metadata`"),
            "{path}: {reason}"
        );
    }
    // Only the first key counts: a key of that name further down, or a key
    // that merely begins with the same letters, is the deployment's choice.
    for path in ["app_metadata.user_metadata", "user_metadata_copy.tenant_id"] {
        let mut entry = default_entry();
        entry["tenant_claim"] = json!(path);
        Config::from_value(json!({"issuers": [entry]}), [])
            .unwrap_or_else(|e| panic!("{path}: {e}"));
    }
}

#[test]
fn an_mcp_audience_must_be_the_resource_the_server_advertises() {
    fn read(
        audiences: &[&str],
        resource: Option<&str>,
    ) -> Result<Config, gnomon::config::ConfigError> {
        let issuers: Vec<Value> = audiences
            .iter()
            .enumerate()
            .map(|(i, audience)| {
                json!({
                    "iss": format!("https://idp{i}.test/auth/v1"),
                    "jwks_url": format!("https://idp{i}.test/jwks.json"),
                    "audiences": [AUD],
                    "mcp_audience": audience,
                    "algorithms": ["ES256"],
                })
            })
            .collect();
        let mut config = json!({"issuers": issuers});
        if let Some(resource) = resource {
            config["mcp"] = json!({"resource": resource});
        }
        Config::from_value(config, [])
    }
    let resource = "https://gnomon.example/mcp";

    // A client asks for a token for the resource the metadata names (RFC
    // 8707), so that is the audience its token carries.
    read(&[resource, resource], Some(resource)).unwrap();
    for audiences in [
        &["https://other.example/mcp"][..],
        &[resource, "https://gnomon.example/mcp/"],
    ] {
        let reason = read(audiences, Some(resource))
            .err()
            .unwrap_or_else(|| panic!("{audiences:?} should be refused"))
            .to_string();
        assert!(
            reason.contains("`mcp_audience`") && reason.contains("`mcp.resource`"),
            "{reason}"
        );
        assert!(!reason.contains("other.example"), "{reason}");
    }
    // Left out, the resource is the listen address's, which only a loopback
    // server uses, and no audience is checked against it.
    read(&["https://other.example/mcp"], None).unwrap();
}

#[test]
fn the_jwks_timing_has_bounds_and_the_refusal_says_which() {
    fn read(entry: Value) -> Result<Config, gnomon::config::ConfigError> {
        Config::from_value(json!({"issuers": [entry]}), [])
    }
    let remote = json!({
        "iss": ISS,
        "jwks_url": "https://idp.test/auth/v1/.well-known/jwks.json",
        "audiences": [AUD],
        "mcp_audience": MCP_AUD,
        "algorithms": ["ES256"],
    });
    let with = |key: &str, value: Value| {
        let mut entry = remote.clone();
        entry[key] = value;
        entry
    };

    // A JWKS is used for at most an hour, so a withdrawn key stops working
    // within that time whatever the configuration says.
    assert_eq!(gnomon::auth::MAX_JWKS_CACHE_SECONDS, 3600);
    read(with("jwks_cache_seconds", json!(3600))).unwrap();
    read(with("jwks_cache_seconds", json!(0))).unwrap();
    for seconds in [3601, u64::MAX] {
        let reason = read(with("jwks_cache_seconds", json!(seconds)))
            .err()
            .unwrap_or_else(|| panic!("{seconds} should be refused"))
            .to_string();
        assert!(reason.contains("`jwks_cache_seconds`"), "{reason}");
    }

    // A cooldown of 0 lets each invented `kid` fetch the JWKS. Only a JWKS on
    // the same machine, as a test serves, may have it.
    read(with("jwks_refresh_cooldown_seconds", json!(1))).unwrap();
    let reason = read(with("jwks_refresh_cooldown_seconds", json!(0)))
        .expect_err("a cooldown of 0 for a remote JWKS should be refused")
        .to_string();
    assert!(
        reason.contains("`jwks_refresh_cooldown_seconds`"),
        "{reason}"
    );
    let mut local = with("jwks_refresh_cooldown_seconds", json!(0));
    local["jwks_url"] = json!("http://127.0.0.1:9/jwks.json");
    read(local).unwrap();
}

#[test]
fn the_configuration_reads_issuers_and_refuses_the_ones_that_do_not_hold_together() {
    fn read(issuers: Value) -> Result<Config, gnomon::config::ConfigError> {
        Config::from_value(json!({"issuers": issuers}), [])
    }
    let good = json!({
        "iss": ISS,
        "jwks_url": "https://idp.test/auth/v1/.well-known/jwks.json",
        "audiences": [AUD],
        "mcp_audience": MCP_AUD,
        "algorithms": ["ES256"],
    });
    let read_good = read(json!([good.clone()])).unwrap();
    let entry = &read_good.issuers[0];
    assert_eq!(entry.tenant_claim, "app_metadata.tenant_id");
    assert_eq!(entry.jwks_cache_seconds, 600);
    assert_eq!(entry.jwks_refresh_cooldown_seconds, 30);
    assert_eq!(Config::default().issuers.len(), 0);

    let changed = |f: &dyn Fn(&mut Value)| {
        let mut v = good.clone();
        f(&mut v);
        read(json!([v]))
    };
    // Each of these is refused for its own reason, and none repeats a value
    // of the entry.
    let url_parts = "it must have no user name, password, query or fragment";
    let refused: Vec<(&str, &str, Result<Config, _>)> = vec![
        (
            "a plain http JWKS on another host",
            "it must be an https URL, or an http URL for a loopback host",
            changed(&|v| v["jwks_url"] = json!("http://idp.test/jwks.json")),
        ),
        (
            "a JWKS URL of another scheme",
            "it must be an https URL",
            changed(&|v| v["jwks_url"] = json!("ftp://idp.test/jwks.json")),
        ),
        (
            "a JWKS URL with a user name",
            url_parts,
            changed(&|v| v["jwks_url"] = json!("https://u:p@idp.test/jwks.json")),
        ),
        (
            "a JWKS URL with a password and no user name",
            url_parts,
            changed(&|v| v["jwks_url"] = json!("https://:p@idp.test/jwks.json")),
        ),
        (
            "a JWKS URL with a query",
            url_parts,
            changed(&|v| v["jwks_url"] = json!("https://idp.test/jwks.json?u=p")),
        ),
        (
            "a JWKS URL with a fragment",
            url_parts,
            changed(&|v| v["jwks_url"] = json!("https://idp.test/jwks.json#u:p")),
        ),
        (
            "a URL that is no URL",
            "it must be a URL",
            changed(&|v| v["jwks_url"] = json!("idp.test")),
        ),
        (
            "no key source",
            "name a key source",
            changed(&|v| {
                v.as_object_mut().unwrap().remove("jwks_url");
            }),
        ),
        (
            "two key sources",
            "not both",
            changed(&|v| v["hs256_secret_env"] = json!("SECRET_ENV")),
        ),
        (
            "a secret that is in the file",
            "it must be the name of an environment variable",
            changed(&|v| {
                v.as_object_mut().unwrap().remove("jwks_url");
                v["hs256_secret_env"] = json!("not a variable name");
                v["algorithms"] = json!(["HS256"]);
            }),
        ),
        (
            "HS256 for a JWKS",
            "HS256 is for an issuer with `hs256_secret_env`",
            changed(&|v| v["algorithms"] = json!(["ES256", "HS256"])),
        ),
        (
            "an asymmetric algorithm for a secret",
            "allows HS256 and no other algorithm",
            changed(&|v| {
                v.as_object_mut().unwrap().remove("jwks_url");
                v["hs256_secret_env"] = json!("SECRET_ENV");
            }),
        ),
        (
            "no algorithms",
            "`algorithms` is empty",
            changed(&|v| v["algorithms"] = json!([])),
        ),
        (
            "an algorithm that does not exist, such as none",
            "algorithms[0]: expected one of `ES256`",
            changed(&|v| v["algorithms"] = json!(["none", "sk-Secret-0123"])),
        ),
        (
            "an algorithm twice",
            "`algorithms` lists one twice",
            changed(&|v| v["algorithms"] = json!(["ES256", "ES256"])),
        ),
        (
            "no audience",
            "`audiences` needs at least one non-empty audience",
            changed(&|v| v["audiences"] = json!([])),
        ),
        (
            "the MCP audience in the API's",
            "`mcp_audience` is also in `audiences`",
            changed(&|v| v["audiences"] = json!([AUD, MCP_AUD])),
        ),
        (
            "no MCP audience",
            "`mcp_audience` is missing",
            changed(&|v| {
                v.as_object_mut().unwrap().remove("mcp_audience");
            }),
        ),
        (
            "an empty typ",
            "`typ` is empty",
            changed(&|v| v["typ"] = json!("")),
        ),
        (
            "a tenant path with an empty key",
            "`tenant_claim` is a path of keys joined by dots",
            changed(&|v| v["tenant_claim"] = json!("app_metadata..tenant_id")),
        ),
        // The user can edit `user_metadata`, so a Tenant read from it would
        // be the user's to choose (story 71).
        (
            "a tenant path into user_metadata",
            "must not lead into `user_metadata`",
            changed(&|v| v["tenant_claim"] = json!("user_metadata.tenant_id")),
        ),
        (
            "a tenant path that is user_metadata",
            "must not lead into `user_metadata`",
            changed(&|v| v["tenant_claim"] = json!("user_metadata")),
        ),
        (
            "a key it does not have",
            "unknown field",
            changed(&|v| v["jku"] = json!("https://evil.test")),
        ),
        (
            "an issuer twice",
            "its `iss` is the same as an earlier issuer's",
            read(json!([good.clone(), good.clone()])),
        ),
    ];
    for (what, reason, result) in refused {
        let err = result
            .err()
            .unwrap_or_else(|| panic!("{what} should be refused"));
        assert!(err.to_string().contains(reason), "{what}: {err}");
        for secret in ["SECRET_ENV", "evil.test", "u:p", "u=p", "sk-Secret"] {
            assert!(!err.to_string().contains(secret), "{what}: {err}");
        }
    }
    // A loopback host may use plain http, which a local JWKS needs.
    for url in [
        "http://127.0.0.1:9/jwks.json",
        "http://localhost/jwks.json",
        "http://[::1]:9/jwks.json",
    ] {
        read(json!([{
            "iss": ISS, "jwks_url": url, "audiences": [AUD],
            "mcp_audience": MCP_AUD, "algorithms": ["ES256"],
        }]))
        .unwrap_or_else(|e| panic!("{url}: {e}"));
    }
}

#[test]
fn the_configuration_reads_issuers_from_toml() {
    let config = Config::from_toml(
        r#"
        [[issuers]]
        iss = "https://project.example/auth/v1"
        jwks_url = "https://project.example/auth/v1/.well-known/jwks.json"
        audiences = ["authenticated"]
        mcp_audience = "https://gnomon.example/mcp"
        algorithms = ["ES256", "RS256"]
        tenant_claim = "app_metadata.tenant_id"
        "#,
        [],
    )
    .unwrap();
    assert_eq!(config.issuers.len(), 1);
}
