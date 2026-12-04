//! Unpruned BM25, the reference the full-text branch is tested against
//! (#87). `bm25.sql` creates it in a schema of its own, so it ships in no
//! migration. Its comment says how it scores.

use tokio_postgres::types::Type;
use uuid::Uuid;

use super::timestamptz::Timestamptz;

/// The full-text branch of Search.
pub const BRANCH: &str = "gnomon.search_full_text";
/// The reference.
pub const UNPRUNED: &str = "gnomon_test.search_full_text_unpruned";

/// Creates the reference, as the superuser, in a database that has the
/// migrations.
pub async fn install(admin: &tokio_postgres::Client) {
    admin.batch_execute(include_str!("bm25.sql")).await.unwrap();
}

/// One ranked text: its ID, its score and its rank.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ranked {
    pub id: Uuid,
    pub score: f64,
    pub rank: i64,
}

/// What `function`, [`BRANCH`] or [`UNPRUNED`], returns for `query` in the
/// transaction `tx`, at a limit of `limit`.
pub async fn ranked(
    tx: &tokio_postgres::Transaction<'_>,
    function: &str,
    tenant: gnomon::TenantId,
    query: &str,
    valid_at: jiff::Timestamp,
    known_at: Option<jiff::Timestamp>,
    limit: i32,
) -> Vec<Ranked> {
    tx.query_typed(
        &format!("select id, score, rank from {function}($1, $2, $3, $4, $5)"),
        &[
            (&tenant.0, Type::UUID),
            (&query, Type::TEXT),
            (&Timestamptz(valid_at), Type::TIMESTAMPTZ),
            (&known_at.map(Timestamptz), Type::TIMESTAMPTZ),
            (&limit, Type::INT4),
        ],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| Ranked {
        id: r.get(0),
        score: r.get(1),
        rank: r.get(2),
    })
    .collect()
}

/// The share of `expected`'s IDs that `got` holds: recall at the length of
/// `expected`, 1 when both are empty.
pub fn recall(got: &[Uuid], expected: &[Uuid]) -> f64 {
    if expected.is_empty() {
        return 1.0;
    }
    let found = expected.iter().filter(|id| got.contains(id)).count();
    found as f64 / expected.len() as f64
}
