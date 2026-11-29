//! One branch of Search, through the one Search call (#86): the request
//! weights every other branch and signal 0, so the fused order is the
//! branch's own, and each result says the branch's rank and measure.

use gnomon::{
    AsOf, Caller, Error, Scope, SearchHit, SearchRequest, SearchResult, SearchWeights, TenantId,
    VersionId, Versioned,
};

const NONE: SearchWeights = SearchWeights {
    vector: 0.0,
    full_text: 0.0,
    neighbourhood: 0.0,
    mentions: 0.0,
    connectedness: 0.0,
};

/// Only the full-text branch adds results.
pub const FULL_TEXT: SearchWeights = SearchWeights {
    full_text: 1.0,
    ..NONE
};

/// Only the vector branch adds results.
pub const VECTOR: SearchWeights = SearchWeights {
    vector: 1.0,
    ..NONE
};

/// A Version one branch found: its rank there, and its BM25 score or its
/// cosine distance.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub version: VersionId,
    pub of: Versioned,
    pub scope: Scope,
    pub value: f64,
    pub rank: i64,
}

/// What the full-text branch finds, in a world that holds only Versions.
pub async fn full_text(
    caller: &Caller<'_>,
    tenant: TenantId,
    query: &str,
    as_of: AsOf,
    limit: i32,
) -> Result<Vec<Found>, Error> {
    let request = SearchRequest::text(query, as_of).weights(FULL_TEXT);
    let results = caller.search(tenant, &request, limit).await?;
    Ok(found(&results, |r| r.full_text))
}

/// What the vector branch finds, in a world that holds only Versions.
pub async fn vector(
    caller: &Caller<'_>,
    tenant: TenantId,
    query: &[f32],
    as_of: AsOf,
    limit: i32,
) -> Result<Vec<Found>, Error> {
    let request = SearchRequest::text("", as_of)
        .with_embedding(query)
        .weights(VECTOR);
    let results = caller.search(tenant, &request, limit).await?;
    Ok(found(&results, |r| r.vector))
}

/// The results as `branch` ranked them. Each is a Version, and its place in
/// the fused list is its rank in the branch.
fn found(
    results: &[SearchResult],
    branch: impl Fn(&SearchResult) -> Option<gnomon::BranchRank<f64>>,
) -> Vec<Found> {
    results
        .iter()
        .map(|r| {
            let SearchHit::Version { version, of } = r.hit else {
                panic!("the test holds only Versions, and Search found {:?}", r.hit);
            };
            let b = branch(r).expect("the branch that adds results ranked each of them");
            assert_eq!(
                b.rank, r.rank,
                "one branch's order is the fused order: {r:?}"
            );
            Found {
                version,
                of,
                scope: r.scope.clone(),
                value: b.value,
                rank: b.rank,
            }
        })
        .collect()
}
