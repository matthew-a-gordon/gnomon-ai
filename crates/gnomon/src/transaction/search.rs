//! Search, Resolution and embeddings.

use std::collections::HashMap;

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::Transaction;
use crate::{
    BranchRank, CommunityId, EdgeId, Error, FullTextNameMatch, LastingCommunityId, Mention, NodeId,
    ResolutionCandidate, Scope, SearchHit, SearchRequest, SearchResult, SignalRank, SummaryId,
    VectorNameMatch, VersionId, Versioned,
};

/// Search, Resolution and embeddings.
impl Transaction {
    /// As [`Caller::store_embedding`](crate::Caller::store_embedding), in
    /// this transaction.
    pub async fn store_embedding(
        &mut self,
        scope: &Scope,
        text_hash: &str,
        embedding: &[f32],
    ) -> Result<(), Error> {
        let call = self.call();
        self.query(
            "select gnomon.store_embedding($1, $2, $3, $4)",
            &[
                (&self.tenant.0, Type::UUID),
                (&scope.as_str(), Type::TEXT),
                (&text_hash, Type::TEXT),
                (&embedding, Type::FLOAT4_ARRAY),
            ],
        )
        .await?;
        self.done(call, ())
    }

    /// As [`Caller::resolve`](crate::Caller::resolve), in this transaction.
    pub async fn resolve(
        &mut self,
        mention: &Mention<'_>,
        limit: i32,
    ) -> Result<Vec<ResolutionCandidate>, Error> {
        let call = self.call();
        let embedding: Option<Vec<f32>> = mention.embedding.map(<[f32]>::to_vec);
        let rows = self
            .query(
                "select node_id, scope, name, alias, score, rank,
                        full_text_version_id, full_text_name, full_text_alias,
                        full_text_score, full_text_rank,
                        vector_version_id, vector_name, vector_alias, vector_distance,
                        vector_rank
                 from gnomon.resolve($1, $2, $3, $4, $5)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&mention.text, Type::TEXT),
                    (&embedding, Type::FLOAT4_ARRAY),
                    (&mention.valid_at, Type::TIMESTAMPTZ),
                    (&limit, Type::INT4),
                ],
            )
            .await?;
        let candidates = rows
            .iter()
            .map(|r| ResolutionCandidate {
                node: NodeId(r.get(0)),
                scope: Scope::new(r.get::<_, String>(1)),
                name: r.get(2),
                alias: r.get(3),
                score: r.get(4),
                rank: r.get(5),
                full_text: r
                    .get::<_, Option<uuid::Uuid>>(6)
                    .map(|version| FullTextNameMatch {
                        version: VersionId(version),
                        name: r.get(7),
                        alias: r.get(8),
                        score: r.get(9),
                        rank: r.get(10),
                    }),
                vector: r
                    .get::<_, Option<uuid::Uuid>>(11)
                    .map(|version| VectorNameMatch {
                        version: VersionId(version),
                        name: r.get(12),
                        alias: r.get(13),
                        distance: r.get(14),
                        rank: r.get(15),
                    }),
            })
            .collect();
        self.done(call, candidates)
    }

    /// As [`Caller::search`](crate::Caller::search), in this transaction.
    pub async fn search(
        &mut self,
        request: &SearchRequest<'_>,
        limit: i32,
    ) -> Result<Vec<SearchResult>, Error> {
        let call = self.call();
        let embedding: Option<Vec<f32>> = request.embedding.map(<[f32]>::to_vec);
        let seeds: Vec<uuid::Uuid> = request.seeds.iter().map(|n| n.0).collect();
        let w = &request.weights;
        let rows = self
            .query(
                "select kind, id, node_id, edge_id, scope, score, rank,
                        vector_distance, vector_rank, full_text_score, full_text_rank,
                        neighbourhood_depth, neighbourhood_rank, mentions, mentions_rank,
                        connectedness, connectedness_rank
                 from gnomon.search($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&request.text, Type::TEXT),
                    (&embedding, Type::FLOAT4_ARRAY),
                    (&request.as_of.valid_at, Type::TIMESTAMPTZ),
                    (&request.as_of.known_at, Type::TIMESTAMPTZ),
                    (&seeds, Type::UUID_ARRAY),
                    (&request.depth, Type::INT4),
                    (&w.vector, Type::FLOAT8),
                    (&w.full_text, Type::FLOAT8),
                    (&w.neighbourhood, Type::FLOAT8),
                    (&w.mentions, Type::FLOAT8),
                    (&w.connectedness, Type::FLOAT8),
                    (&limit, Type::INT4),
                ],
            )
            .await?;
        let mut results: Vec<SearchResult> = rows.iter().map(search_result).collect();
        // A Community's lasting ID is not in the Search result of the Store, so
        // the ones the page holds are read in one more query, under the same
        // policies.
        let communities: Vec<uuid::Uuid> = results
            .iter()
            .filter_map(|r| match r.hit {
                SearchHit::Community(c) => Some(c.0),
                _ => None,
            })
            .collect();
        if !communities.is_empty() {
            let lasting = self
                .query(
                    "select id, lasting_id from gnomon.community
                     where tenant_id = $1 and id = any($2)",
                    &[
                        (&self.tenant.0, Type::UUID),
                        (&communities, Type::UUID_ARRAY),
                    ],
                )
                .await?;
            let lasting: HashMap<uuid::Uuid, uuid::Uuid> =
                lasting.iter().map(|r| (r.get(0), r.get(1))).collect();
            for result in &mut results {
                if let SearchHit::Community(c) = result.hit {
                    result.lasting_community = lasting.get(&c.0).copied().map(LastingCommunityId);
                }
            }
        }
        self.done(call, results)
    }
}

fn search_result(r: &Row) -> SearchResult {
    let id: uuid::Uuid = r.get(1);
    let node: Option<uuid::Uuid> = r.get(2);
    let hit = match r.get::<_, &str>(0) {
        "summary" => SearchHit::Summary {
            summary: SummaryId(id),
            node: NodeId(node.expect("a Summary describes a Node")),
        },
        "community" => SearchHit::Community(CommunityId(id)),
        "version" => SearchHit::Version {
            version: VersionId(id),
            of: match node {
                Some(node) => Versioned::Node(NodeId(node)),
                None => Versioned::Edge(EdgeId(r.get(3))),
            },
        },
        other => unreachable!("gnomon.search returns no {other} results"),
    };
    let branch = |value: usize, rank: usize| {
        r.get::<_, Option<i64>>(rank).map(|rank| BranchRank {
            value: r.get::<_, f64>(value),
            rank,
        })
    };
    SearchResult {
        hit,
        lasting_community: None,
        scope: Scope::new(r.get::<_, String>(4)),
        score: r.get(5),
        rank: r.get(6),
        vector: branch(7, 8),
        full_text: branch(9, 10),
        neighbourhood: r.get::<_, Option<i64>>(12).map(|rank| BranchRank {
            value: r.get(11),
            rank,
        }),
        mentions: SignalRank {
            count: r.get(13),
            rank: r.get(14),
        },
        connectedness: SignalRank {
            count: r.get(15),
            rank: r.get(16),
        },
    }
}
