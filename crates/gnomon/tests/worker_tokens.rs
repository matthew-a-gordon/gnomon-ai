//! Worker tokens and the queue trust set (#64, ADR-0018), at the verifier's
//! seam: a worker issuer's entry, `Verifier::verify` with each `Route`, and
//! `mint_worker_token`. Each refusal asserts its reason, so a token refused
//! for another reason does not pass for it. Nothing here needs a database
//! or a network: a worker issuer's key is in its entry.
//!
//! The conformance cases in `cases/tokens` cover the same refusals through
//! the error code `unauthenticated`, on every surface that verifies a JWT.

#![allow(clippy::unwrap_used)]

mod issuer;

use std::time::Duration;

use gnomon::auth::{
    AuthError, CLOCK_SKEW, DEFAULT_WORKER_TOKEN_SECONDS, IssuerConfig, MAX_WORKER_TOKEN_SECONDS,
    MintError, Route, SigningAlgorithm, Verifier, WorkerSigningKey, mint_worker_token,
};
use gnomon::config::Config;
use gnomon::{Scope, TenantId};
use issuer::{
    JwksServer, SigningKey, WORKER_AUDIENCE, WORKER_ISS, WORKER_TYP, WorkerKey, at, claims, forge,
    worker_claims,
};
use serde_json::{Value, json};
use uuid::Uuid;

const ISS: &str = "https://idp.test/auth/v1";
const AUD: &str = "authenticated";
const MCP_AUD: &str = "https://gnomon.test/mcp";
const TENANT: &str = "6f1d3a52-9c1e-4c0b-8f0e-2d5b7c9a1e44";

fn user_entry(url: &str) -> Value {
    json!({
        "iss": ISS,
        "jwks_url": url,
        "audiences": [AUD],
        "mcp_audience": MCP_AUD,
        "algorithms": ["ES256"],
    })
}

fn read(entries: Value) -> Result<Config, gnomon::config::ConfigError> {
    Config::from_value(json!({ "issuers": entries }), [])
}

fn verifier(entries: Value) -> Verifier {
    let issuers: Vec<IssuerConfig> = serde_json::from_value(entries).unwrap();
    Verifier::with_env(&issuers, |_| None).unwrap()
}

/// A user issuer behind a local JWKS, a worker issuer with `worker`'s key,
/// and the verifier that trusts both.
struct Both {
    user: SigningKey,
    worker: WorkerKey,
    verifier: Verifier,
    _jwks: JwksServer,
}

async fn both(worker: WorkerKey) -> Both {
    let user = SigningKey::es256("k1");
    let jwks = JwksServer::start(&[&user]).await;
    let verifier = verifier(json!([user_entry(&jwks.url), worker.entry()]));
    Both {
        user,
        worker,
        verifier,
        _jwks: jwks,
    }
}

impl Both {
    fn user_token(&self, aud: &str) -> String {
        self.user.sign(&claims(ISS, aud, TENANT, &["support"]))
    }

    fn worker_token(&self, claims: &Value) -> String {
        self.worker.sign_with(&self.worker.header(), claims)
    }
}

#[test]
fn a_worker_issuer_is_read_with_its_ed25519_or_p256_public_key() {
    for key in [WorkerKey::eddsa(), WorkerKey::es256()] {
        let config = read(json!([
            user_entry("https://idp.test/jwks.json"),
            key.entry()
        ]))
        .unwrap_or_else(|e| panic!("{:?}: {e}", key.alg));
        let worker = &config.issuers[1];
        assert!(worker.worker);
        assert_eq!(worker.mcp_audience, None);
        assert!(
            !config.issuers[0].worker,
            "an entry is a user issuer by default"
        );
    }
}

#[test]
fn a_worker_issuer_that_breaks_a_rule_is_refused() {
    let key = WorkerKey::eddsa();
    let user = user_entry("https://idp.test/jwks.json");
    let changed = |f: &dyn Fn(&mut Value)| {
        let mut worker = key.entry();
        f(&mut worker);
        read(json!([user.clone(), worker]))
    };
    let p384 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384)
        .unwrap()
        .public_key_pem();
    let mut user_with_worker_typ = user.clone();
    // `typ` is compared without regard to case.
    user_with_worker_typ["typ"] = json!("Gnomon-Worker+JWT");
    let mut user_with_public_key = user.clone();
    user_with_public_key["public_keys"] = json!([key.listed()]);
    let other = WorkerKey::eddsa().with_kid("worker-2");
    let p256 = WorkerKey::es256().with_kid("worker-2");
    let refused: Vec<(&str, Result<Config, _>)> = vec![
        (
            "a JWKS",
            changed(&|v| v["jwks_url"] = json!("https://idp.test/jwks.json")),
        ),
        (
            "a shared secret",
            changed(&|v| v["hs256_secret_env"] = json!("SECRET_ENV")),
        ),
        (
            "no public key",
            changed(&|v| {
                v.as_object_mut().unwrap().remove("public_keys");
            }),
        ),
        (
            "an empty list of public keys",
            changed(&|v| v["public_keys"] = json!([])),
        ),
        (
            "the old single `public_key`",
            changed(&|v| {
                v.as_object_mut().unwrap().remove("public_keys");
                v["public_key"] = json!(key.public_pem);
            }),
        ),
        (
            "a public key that is not PEM",
            changed(&|v| v["public_keys"][0]["pem"] = json!("MCowBQYDK2VwAyEA")),
        ),
        (
            "a private key where the public key goes",
            changed(&|v| v["public_keys"][0]["pem"] = json!(key.private_pem)),
        ),
        (
            "a P-384 key",
            changed(&|v| v["public_keys"][0]["pem"] = json!(p384)),
        ),
        (
            "a key with no kid",
            changed(&|v| {
                v["public_keys"][0].as_object_mut().unwrap().remove("kid");
            }),
        ),
        (
            "a key with an empty kid",
            changed(&|v| v["public_keys"][0]["kid"] = json!("")),
        ),
        (
            "two keys under one kid",
            read(json!([
                user.clone(),
                WorkerKey::entry_for(&[&key, &other.with_kid(&key.kid)])
            ])),
        ),
        (
            "an algorithm that is not its key's",
            changed(&|v| v["algorithms"] = json!(["ES256"])),
        ),
        (
            "an algorithm no key uses",
            changed(&|v| v["algorithms"] = json!(["EdDSA", "ES256"])),
        ),
        (
            "a key whose algorithm the issuer does not allow",
            changed(&|v| {
                v["public_keys"] = json!([key.listed(), p256.listed()]);
            }),
        ),
        ("no audience", changed(&|v| v["audiences"] = json!([]))),
        (
            "an MCP audience",
            changed(&|v| v["mcp_audience"] = json!("https://gnomon.test/worker-mcp")),
        ),
        (
            "no typ",
            changed(&|v| {
                v.as_object_mut().unwrap().remove("typ");
            }),
        ),
        ("an empty typ", changed(&|v| v["typ"] = json!(""))),
        (
            "a tenant path into user_metadata",
            changed(&|v| v["tenant_claim"] = json!("user_metadata.tenant_id")),
        ),
        (
            "a user issuer's typ",
            read(json!([user_with_worker_typ, key.entry()])),
        ),
        (
            "a user issuer's API audience",
            changed(&|v| v["audiences"] = json!([WORKER_AUDIENCE, AUD])),
        ),
        (
            "a user issuer's MCP audience",
            changed(&|v| v["audiences"] = json!([MCP_AUD])),
        ),
        ("a user issuer's iss", changed(&|v| v["iss"] = json!(ISS))),
        (
            "a public key on a user issuer",
            read(json!([user_with_public_key])),
        ),
    ];
    let secret = key.private_pem.lines().nth(1).unwrap().to_owned();
    for (what, result) in refused {
        let err = result
            .err()
            .unwrap_or_else(|| panic!("{what} should be refused"));
        for value in [secret.as_str(), "MCowBQYDK2VwAyEA", "SECRET_ENV"] {
            assert!(!err.to_string().contains(value), "{what}: {err}");
        }
    }
}

#[test]
fn a_worker_issuer_is_read_from_toml_with_its_key_inline() {
    let key = WorkerKey::eddsa();
    let config = Config::from_toml(
        &format!(
            r#"
            [[issuers]]
            iss = "{WORKER_ISS}"
            worker = true
            audiences = ["{WORKER_AUDIENCE}"]
            algorithms = ["EdDSA"]
            typ = "{WORKER_TYP}"

            [[issuers.public_keys]]
            kid = "2026-11"
            pem = """
            {}"""

            [[issuers.public_keys]]
            kid = "2026-12"
            pem = """
            {}"""
            "#,
            key.public_pem,
            WorkerKey::eddsa().public_pem,
        ),
        [],
    )
    .unwrap();
    assert!(config.issuers[0].worker);
    let kids: Vec<&str> = config.issuers[0]
        .public_keys
        .iter()
        .map(|k| k.kid.as_str())
        .collect();
    assert_eq!(kids, ["2026-11", "2026-12"]);
}

/// A key rotation (story 70): the deployment lists the new key beside the
/// old, mints with the new, and drops the old once the last token it signed
/// has expired. While both are listed both verify, and once the old is
/// dropped its tokens are refused. A token is matched to a key by its
/// `kid` alone, so a `kid` the issuer does not list, or none, is refused.
#[tokio::test]
async fn a_worker_issuer_rotates_its_keys_by_kid() {
    let old = WorkerKey::eddsa().with_kid("2026-11");
    let new = WorkerKey::eddsa().with_kid("2026-12");
    let claims = worker_claims(TENANT, "support");
    let by_old = old.sign_with(&old.header(), &claims);
    let by_new = new.sign_with(&new.header(), &claims);

    let both = verifier(json!([WorkerKey::entry_for(&[&old, &new])]));
    for (what, token) in [("old", &by_old), ("new", &by_new)] {
        both.verify(token, Route::Queue)
            .await
            .unwrap_or_else(|e| panic!("the {what} key: {e:?}"));
    }

    let rotated = verifier(json!([new.entry()]));
    rotated.verify(&by_new, Route::Queue).await.unwrap();
    assert_eq!(
        rotated.verify(&by_old, Route::Queue).await.unwrap_err(),
        AuthError::UnknownKey,
        "a dropped key"
    );

    let mut unknown = new.header();
    unknown.kid = Some("2027-01".into());
    let mut none = new.header();
    none.kid = None;
    // The new key's `kid` on a token the old key signed: the `kid` picks
    // the key, and the signature is checked under it.
    let mut borrowed = old.header();
    borrowed.kid = Some(new.kid.clone());
    let refusals = [
        (
            "an unknown kid",
            new.sign_with(&unknown, &claims),
            AuthError::UnknownKey,
        ),
        (
            "no kid",
            new.sign_with(&none, &claims),
            AuthError::UnknownKey,
        ),
        (
            "another key's signature under the new kid",
            old.sign_with(&borrowed, &claims),
            AuthError::Signature,
        ),
    ];
    for (what, token, reason) in refusals {
        assert_eq!(
            both.verify(&token, Route::Queue).await.unwrap_err(),
            reason,
            "{what}"
        );
    }

    // A rotation may move to the other algorithm, and a token's `alg` must
    // then be that of the key its `kid` names.
    let p256 = WorkerKey::es256().with_kid("2027-01");
    let mixed = verifier(json!([WorkerKey::entry_for(&[&old, &p256])]));
    mixed.verify(&by_old, Route::Queue).await.unwrap();
    mixed
        .verify(&p256.sign_with(&p256.header(), &claims), Route::Queue)
        .await
        .unwrap();
    let mut wrong_alg = old.header();
    wrong_alg.kid = Some(p256.kid.clone());
    assert_eq!(
        mixed
            .verify(&old.sign_with(&wrong_alg, &claims), Route::Queue)
            .await
            .unwrap_err(),
        AuthError::UnknownKey
    );
}

#[tokio::test]
async fn a_worker_token_is_accepted_on_the_queue_routes_and_no_other() {
    let b = both(WorkerKey::eddsa()).await;
    let claims = worker_claims(TENANT, "support");
    let token = b.worker_token(&claims);

    let verified = b.verifier.verify(&token, Route::Queue).await.unwrap();
    assert_eq!(verified.issuer(), WORKER_ISS);
    assert_eq!(&Value::Object(verified.claims().clone()), &claims);
    verified
        .check_tenant(Some(TenantId(TENANT.parse().unwrap())))
        .unwrap();

    for route in [Route::Api, Route::Mcp] {
        assert_eq!(
            b.verifier.verify(&token, route).await.unwrap_err(),
            AuthError::NotForRoute,
            "{route:?}"
        );
    }
}

#[tokio::test]
async fn a_user_token_is_refused_on_the_queue_routes() {
    let b = both(WorkerKey::eddsa()).await;
    for aud in [AUD, MCP_AUD, WORKER_AUDIENCE] {
        assert_eq!(
            b.verifier
                .verify(&b.user_token(aud), Route::Queue)
                .await
                .unwrap_err(),
            AuthError::NotForRoute,
            "{aud}"
        );
    }
    b.verifier
        .verify(&b.user_token(AUD), Route::Api)
        .await
        .expect("the same token is a user's");
}

#[tokio::test]
async fn a_user_token_that_claims_the_worker_role_is_refused() {
    let b = both(WorkerKey::eddsa()).await;
    for (route, aud) in [(Route::Api, AUD), (Route::Mcp, MCP_AUD)] {
        let mut claims = claims(ISS, aud, TENANT, &["support"]);
        claims["role"] = json!("gnomon_worker");
        assert_eq!(
            b.verifier
                .verify(&b.user.sign(&claims), route)
                .await
                .unwrap_err(),
            AuthError::Role,
            "{route:?}"
        );
    }
}

#[tokio::test]
async fn a_worker_token_needs_the_worker_role_a_tenant_and_a_short_expiry() {
    let b = both(WorkerKey::eddsa()).await;
    let refused = |f: &dyn Fn(&mut Value)| {
        let mut claims = worker_claims(TENANT, "support");
        f(&mut claims);
        b.worker_token(&claims)
    };
    let cases = [
        (
            "the user role",
            refused(&|c| c["role"] = json!("authenticated")),
            AuthError::Role,
        ),
        (
            "no role",
            refused(&|c| {
                c.as_object_mut().unwrap().remove("role");
            }),
            AuthError::Role,
        ),
        (
            "no Tenant",
            refused(&|c| {
                c["app_metadata"]
                    .as_object_mut()
                    .unwrap()
                    .remove("tenant_id");
            }),
            AuthError::MissingClaim,
        ),
        (
            "a Tenant that is not a UUID",
            refused(&|c| c["app_metadata"]["tenant_id"] = json!("acme")),
            AuthError::MissingClaim,
        ),
        (
            "a day's expiry",
            refused(&|c| c["exp"] = json!(at(24 * 3600))),
            AuthError::TooLong,
        ),
        (
            "an expiry just past the longest",
            refused(&|c| {
                let longest = (MAX_WORKER_TOKEN_SECONDS + CLOCK_SKEW.as_secs()) as i64;
                c["exp"] = json!(at(longest + 60));
            }),
            AuthError::TooLong,
        ),
        (
            "an expiry an hour ago",
            refused(&|c| c["exp"] = json!(at(-3600))),
            AuthError::Expired,
        ),
        (
            "no expiry",
            refused(&|c| {
                c.as_object_mut().unwrap().remove("exp");
            }),
            AuthError::MissingClaim,
        ),
        (
            "an audience of the API",
            refused(&|c| c["aud"] = json!(AUD)),
            AuthError::Audience,
        ),
    ];
    for (what, token, reason) in cases {
        assert_eq!(
            b.verifier.verify(&token, Route::Queue).await.unwrap_err(),
            reason,
            "{what}"
        );
    }
    let longest = refused(&|c| c["exp"] = json!(at(MAX_WORKER_TOKEN_SECONDS as i64)));
    b.verifier
        .verify(&longest, Route::Queue)
        .await
        .expect("a token of the longest lifetime is accepted");
}

#[tokio::test]
async fn a_worker_token_needs_its_issuers_typ_and_key() {
    let b = both(WorkerKey::eddsa()).await;
    let claims = worker_claims(TENANT, "support");

    let mut header = b.worker.header();
    header.typ = Some("JWT".into());
    assert_eq!(
        b.verifier
            .verify(&b.worker.sign_with(&header, &claims), Route::Queue)
            .await
            .unwrap_err(),
        AuthError::TokenType
    );
    header.typ = None;
    assert_eq!(
        b.verifier
            .verify(&b.worker.sign_with(&header, &claims), Route::Queue)
            .await
            .unwrap_err(),
        AuthError::TokenType
    );

    // The user issuer's key signs ES256, which the worker issuer does not
    // allow, whatever `typ` it writes.
    let mut user_header = b.user.header();
    user_header.typ = Some(WORKER_TYP.into());
    assert_eq!(
        b.verifier
            .verify(&b.user.sign_with(&user_header, &claims), Route::Queue)
            .await
            .unwrap_err(),
        AuthError::Algorithm
    );

    // Another Ed25519 key, with the worker header and claims.
    let other = WorkerKey::eddsa();
    assert_eq!(
        b.verifier
            .verify(&other.sign_with(&other.header(), &claims), Route::Queue)
            .await
            .unwrap_err(),
        AuthError::Signature
    );

    let none = forge(&json!({"alg": "none", "typ": WORKER_TYP}), &claims, "");
    assert_eq!(
        b.verifier.verify(&none, Route::Queue).await.unwrap_err(),
        AuthError::Algorithm
    );

    // A P-256 worker issuer takes its own key and no other.
    let p256 = both(WorkerKey::es256()).await;
    p256.verifier
        .verify(&p256.worker_token(&claims), Route::Queue)
        .await
        .unwrap();
    let other = WorkerKey::es256();
    assert_eq!(
        p256.verifier
            .verify(&other.sign_with(&other.header(), &claims), Route::Queue)
            .await
            .unwrap_err(),
        AuthError::Signature
    );
    // The user issuer's `kid` names no worker key.
    let mut with_kid = p256.worker.header();
    with_kid.kid = Some("k1".into());
    assert_eq!(
        p256.verifier
            .verify(&p256.worker.sign_with(&with_kid, &claims), Route::Queue)
            .await
            .unwrap_err(),
        AuthError::UnknownKey
    );
}

#[tokio::test]
async fn each_route_lists_the_issuers_it_accepts() {
    let b = both(WorkerKey::eddsa()).await;
    for route in [Route::Api, Route::Mcp] {
        assert_eq!(b.verifier.issuers_for(route).collect::<Vec<_>>(), [ISS]);
    }
    assert_eq!(
        b.verifier.issuers_for(Route::Queue).collect::<Vec<_>>(),
        [WORKER_ISS]
    );
}

fn worker_issuer(key: &WorkerKey) -> IssuerConfig {
    serde_json::from_value(key.entry()).unwrap()
}

#[tokio::test]
async fn a_minted_worker_token_verifies_on_the_queue_routes_only() {
    for key in [WorkerKey::eddsa(), WorkerKey::es256()] {
        let b = both(key).await;
        let signing = WorkerSigningKey::from_pem(&b.worker.private_pem).unwrap();
        let tenant = TenantId(TENANT.parse().unwrap());
        let token = mint_worker_token(
            &worker_issuer(&b.worker),
            &signing,
            None,
            tenant,
            &Scope::new("support"),
            Duration::from_secs(DEFAULT_WORKER_TOKEN_SECONDS),
        )
        .unwrap();

        let header = jsonwebtoken::decode_header(&token).unwrap();
        assert_eq!(header.typ.as_deref(), Some(WORKER_TYP));
        assert_eq!(header.alg, b.worker.alg);
        assert_eq!(header.kid.as_deref(), Some(b.worker.kid.as_str()));
        let verified = b.verifier.verify(&token, Route::Queue).await.unwrap();
        let claims = verified.claims();
        assert_eq!(claims["iss"], WORKER_ISS);
        assert_eq!(claims["aud"], WORKER_AUDIENCE);
        assert_eq!(claims["role"], "gnomon_worker");
        assert_eq!(
            claims["app_metadata"],
            json!({"tenant_id": TENANT, "scopes": ["support"]})
        );
        let lifetime = claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap();
        assert_eq!(lifetime, 900);
        verified.check_tenant(Some(tenant)).unwrap();
        assert_eq!(
            b.verifier.verify(&token, Route::Api).await.unwrap_err(),
            AuthError::NotForRoute
        );
    }
}

#[tokio::test]
async fn a_minted_token_puts_the_tenant_where_its_issuer_reads_it() {
    let key = WorkerKey::eddsa();
    let mut entry = key.entry();
    entry["tenant_claim"] = json!("gnomon.tenant");
    let issuer: IssuerConfig = serde_json::from_value(entry.clone()).unwrap();
    let verifier = verifier(json!([entry]));
    let tenant = TenantId(Uuid::from_u128(7));
    let token = mint_worker_token(
        &issuer,
        &WorkerSigningKey::from_pem(&key.private_pem).unwrap(),
        None,
        tenant,
        &Scope::new("support"),
        Duration::from_secs(60),
    )
    .unwrap();
    let verified = verifier.verify(&token, Route::Queue).await.unwrap();
    assert_eq!(verified.claims()["gnomon"]["tenant"], tenant.0.to_string());
    verified.check_tenant(Some(tenant)).unwrap();
}

#[test]
fn minting_refuses_a_user_issuer_a_wrong_key_and_a_long_lifetime() {
    let ed = WorkerKey::eddsa();
    let p256 = WorkerKey::es256();
    let tenant = TenantId(Uuid::from_u128(7));
    let scope = Scope::new("support");
    let mint = |issuer: &IssuerConfig, key: &WorkerKey, seconds: u64| {
        mint_worker_token(
            issuer,
            &WorkerSigningKey::from_pem(&key.private_pem).unwrap(),
            None,
            tenant,
            &scope,
            Duration::from_secs(seconds),
        )
    };
    let user: IssuerConfig =
        serde_json::from_value(user_entry("https://idp.test/jwks.json")).unwrap();
    assert_eq!(
        mint(&user, &ed, 60).unwrap_err(),
        MintError::NotWorkerIssuer
    );
    assert_eq!(
        mint(&worker_issuer(&p256), &ed, 60).unwrap_err(),
        MintError::KeyAlgorithm
    );
    for seconds in [0, MAX_WORKER_TOKEN_SECONDS + 1] {
        assert_eq!(
            mint(&worker_issuer(&ed), &ed, seconds).unwrap_err(),
            MintError::Lifetime,
            "{seconds}"
        );
    }
    mint(&worker_issuer(&ed), &ed, MAX_WORKER_TOKEN_SECONDS).unwrap();
}

/// During a rotation the issuer lists two keys, so minting is told which
/// `kid` to sign under, and refuses a `kid` it does not list and a signing
/// key that is not the public key listed under it.
#[tokio::test]
async fn minting_during_a_rotation_signs_under_the_kid_it_is_given() {
    let old = WorkerKey::eddsa().with_kid("2026-11");
    let new = WorkerKey::eddsa().with_kid("2026-12");
    let entry = WorkerKey::entry_for(&[&old, &new]);
    let issuer: IssuerConfig = serde_json::from_value(entry.clone()).unwrap();
    let tenant = TenantId(Uuid::from_u128(7));
    let mint = |key: &WorkerKey, kid: Option<&str>| {
        mint_worker_token(
            &issuer,
            &WorkerSigningKey::from_pem(&key.private_pem).unwrap(),
            kid,
            tenant,
            &Scope::new("support"),
            Duration::from_secs(60),
        )
    };

    let token = mint(&new, Some("2026-12")).unwrap();
    let header = jsonwebtoken::decode_header(&token).unwrap();
    assert_eq!(header.kid.as_deref(), Some("2026-12"));
    verifier(json!([entry]))
        .verify(&token, Route::Queue)
        .await
        .unwrap();

    assert_eq!(mint(&new, None).unwrap_err(), MintError::KidNeeded);
    assert_eq!(
        mint(&new, Some("2027-01")).unwrap_err(),
        MintError::UnknownKid
    );
    assert_eq!(
        mint(&old, Some("2026-12")).unwrap_err(),
        MintError::KeyMismatch
    );
    let p256 = WorkerKey::es256();
    assert_eq!(
        mint(&p256, Some("2026-12")).unwrap_err(),
        MintError::KeyAlgorithm
    );
}

#[test]
fn a_signing_key_that_is_not_an_ed25519_or_p256_private_key_is_refused() {
    let ed = WorkerKey::eddsa();
    let rsa = rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)
        .unwrap()
        .serialize_pem();
    let p384 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384)
        .unwrap()
        .serialize_pem();
    let body = ed.private_pem.lines().nth(1).unwrap().to_owned();
    for (what, pem) in [
        ("an empty string", String::new()),
        ("the public key", ed.public_pem.clone()),
        ("an RSA key", rsa),
        ("a P-384 key", p384),
        ("the body without its PEM lines", body.clone()),
        (
            "a PEM whose body is not base64",
            "-----BEGIN PRIVATE KEY-----\n!!!\n-----END PRIVATE KEY-----".into(),
        ),
    ] {
        let err = WorkerSigningKey::from_pem(&pem).unwrap_err();
        assert_eq!(err, MintError::KeyFormat, "{what}");
        assert!(!err.to_string().contains(&body), "{what}");
        assert!(!format!("{err:?}").contains(&body), "{what}");
    }
    let key = WorkerSigningKey::from_pem(&ed.private_pem).unwrap();
    assert!(!format!("{key:?}").contains(&body));
}

fn der_of(pem: &str) -> Vec<u8> {
    use base64::Engine as _;
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .unwrap()
}

fn private_pem_of(der: &[u8]) -> String {
    use base64::Engine as _;
    format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        base64::engine::general_purpose::STANDARD.encode(der)
    )
}

/// The DER of a PKCS #8 key whose outer SEQUENCE holds what `der`'s does,
/// then `extra` bytes of attributes (`[0]`), with each length in the form
/// its size needs (X.690 section 8.1.3).
fn with_attributes(der: &[u8], extra: usize) -> Vec<u8> {
    fn length(n: usize) -> Vec<u8> {
        match n {
            0..0x80 => vec![n as u8],
            0x80..0x100 => vec![0x81, n as u8],
            _ => vec![0x82, (n >> 8) as u8, n as u8],
        }
    }
    assert_eq!(der[0], 0x30);
    assert!(der[1] < 0x80, "the test key's length is in short form");
    let mut inner = der[2..].to_vec();
    if extra > 0 {
        inner.push(0xa0);
        inner.extend(length(extra));
        inner.extend(vec![0; extra]);
    }
    let mut out = vec![0x30];
    out.extend(length(inner.len()));
    out.extend(inner);
    out
}

/// What `from_pem` reads of a key is its algorithm, after the length of the
/// outer SEQUENCE, which is one, two or three bytes as the key's size needs.
/// A length in any other form is not DER, and the key is refused.
#[test]
fn a_signing_keys_length_is_read_in_each_form_der_has_and_no_other() {
    let ed = der_of(&WorkerKey::eddsa().private_pem);
    for (what, extra, first_length_byte) in [
        ("short form", 0, None),
        ("one byte of long form", 100, Some(0x81)),
        ("two bytes of long form", 300, Some(0x82)),
    ] {
        let der = with_attributes(&ed, extra);
        if let Some(byte) = first_length_byte {
            assert_eq!(der[1], byte, "{what}");
        }
        let key = WorkerSigningKey::from_pem(&private_pem_of(&der))
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(key.algorithm(), SigningAlgorithm::EdDSA, "{what}");
    }

    for (what, length) in [
        ("an indefinite length", vec![0x80]),
        ("three bytes of long form", vec![0x83, 0x00, 0x00, ed[1]]),
    ] {
        let mut der = vec![0x30];
        der.extend(length);
        der.extend(&ed[2..]);
        assert_eq!(
            WorkerSigningKey::from_pem(&private_pem_of(&der)).unwrap_err(),
            MintError::KeyFormat,
            "{what}"
        );
    }
}

/// A key's `Debug` names its type and its algorithm, so a log of a
/// configuration says which key is which, and holds none of its bytes.
#[test]
fn a_worker_keys_debug_names_its_type_and_algorithm_and_holds_no_key_bytes() {
    for key in [WorkerKey::eddsa(), WorkerKey::es256()] {
        let alg = format!("{:?}", key.alg);
        let signing = WorkerSigningKey::from_pem(&key.private_pem).unwrap();
        let config = read(json!([
            user_entry("https://idp.test/jwks.json"),
            key.entry()
        ]))
        .unwrap();
        let public = &config.issuers[1].public_keys[0].pem;
        for (type_name, debug, pem) in [
            ("WorkerSigningKey", format!("{signing:?}"), &key.private_pem),
            ("PublicKeyPem", format!("{public:?}"), &key.public_pem),
        ] {
            assert!(debug.starts_with(type_name), "{debug}");
            assert!(debug.contains(&format!("algorithm: {alg}")), "{debug}");
            let first_line = pem.lines().nth(1).unwrap();
            assert!(!debug.contains(first_line), "{debug}");
            assert!(!debug.contains('['), "no list of bytes: {debug}");
        }
    }
}
