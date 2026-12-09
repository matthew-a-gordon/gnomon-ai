use super::*;
use serde_json::json;

fn worker_issuer() -> IssuerConfig {
    serde_json::from_value(json!({
        "iss": "https://worker.example",
        "worker": true,
        "audiences": ["queue"],
        "algorithms": ["EdDSA"],
    }))
    .unwrap()
}

fn worker_claims(exp: u64) -> Map<String, Value> {
    match json!({
        "role": WORKER_ROLE,
        "app_metadata": { "tenant_id": "0b6b5bd8-4f4c-4a40-9d47-6c2f3b3c9a10" },
        "exp": exp,
    }) {
        Value::Object(claims) => claims,
        _ => unreachable!(),
    }
}

/// A worker token's expiry is at most `MAX_WORKER_TOKEN_SECONDS` ahead,
/// give or take `CLOCK_SKEW`: one that expires on that second exactly is
/// accepted, and one a second later is too long.
#[test]
fn a_worker_token_may_expire_on_the_longest_second_and_not_one_later() {
    let now = 1_700_000_000;
    let longest = now + MAX_WORKER_TOKEN_SECONDS + CLOCK_SKEW.as_secs();
    let issuer = worker_issuer();
    assert_eq!(
        check_trust_set(&issuer, &worker_claims(longest), now),
        Ok(())
    );
    assert_eq!(
        check_trust_set(&issuer, &worker_claims(longest + 1), now),
        Err(AuthError::TooLong)
    );
}
