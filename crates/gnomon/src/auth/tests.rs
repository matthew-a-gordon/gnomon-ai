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

/// No binding builds a [`Verifier`], so none reaches the JWKS refresh that a
/// lookup past the cache time starts on a task of its own: the bindings
/// start no background task (ADR-0016, ADR-0030). A `Jwks` is crate-private,
/// and a `Verifier` is the only way to one, so a binding's Rust that names
/// neither `Verifier` nor `gnomon::auth` cannot start that task.
#[test]
fn no_binding_builds_a_verifier() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut read = 0;
    for binding in ["gnomon-python", "gnomon-node"] {
        let mut directories = vec![crates.join(binding).join("src")];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    directories.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                read += 1;
                let source = std::fs::read_to_string(&path).unwrap();
                for (n, line) in source.lines().enumerate() {
                    let code = line.split("//").next().unwrap_or_default();
                    assert!(
                        !code.contains("Verifier") && !code.contains("auth::"),
                        "{}:{}: a binding names the verifier: {line}",
                        path.display(),
                        n + 1
                    );
                }
            }
        }
    }
    assert!(read > 2, "the bindings' sources were found");
}
