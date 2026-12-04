use super::*;
use serde_json::json;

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
