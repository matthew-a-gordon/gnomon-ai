//! Seam 1, the full-text branch of Search (ADR-0010): query text at a
//! valid-at and a known-at instant returns Versions ranked by BM25, filtered
//! by Tenant, Scope and the As-of instants, through the Rust core's Store API
//! against real Postgres. The adversarial cases live in sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{AsOf, Caller, KindOf, NewKind, ValidTime, Versioned};
use gnomon::{NewEdge, NewNode, Patch, Scope};
use jiff::SignedDuration;
use serde_json::json;
use support::bm25::Ranked;
use support::branches::{self, Found};
use support::erasure::{SCOPE, World, assert_search_counts_match_the_token_rows, at, values};
use tokio_postgres::Client;
use tokio_postgres::types::Type;

/// Registers the Kinds these tests search, beside the `account`, `company`
/// and `owns` of the shared World:
///
/// - `customer`, a Node Kind whose `plan` is searchable and whose `code` is
///   not;
/// - `partner`, below `customer`, which inherits that mark and adds `motto`;
/// - `supplies`, an Edge Kind from `customer` to `company` whose `terms` are
///   searchable and whose `note` is not.
async fn searchable_kinds(w: &World) {
    for (name, of, parent, properties, search) in [
        (
            "customer",
            KindOf::Node,
            None,
            json!({ "plan": { "type": "string" }, "code": { "type": "string" } }),
            vec!["plan"],
        ),
        (
            "partner",
            KindOf::Node,
            Some("customer"),
            json!({ "motto": { "type": "string" } }),
            vec!["motto"],
        ),
        (
            "supplies",
            KindOf::Edge {
                source: vec!["customer".into()],
                target: vec!["company".into()],
            },
            None,
            json!({ "terms": { "type": "string" }, "note": { "type": "string" } }),
            vec!["terms"],
        ),
    ] {
        w.caller()
            .register_kind(&NewKind {
                tenant: Some(w.tenant),
                name: name.into(),
                of,
                parent: parent.map(Into::into),
                properties: json!({ "type": "object", "properties": properties }),
                search: search.into_iter().map(Into::into).collect(),
            })
            .await
            .unwrap();
    }
}

/// What a caller finds for `query`, As-of `as_of`, in rank order.
async fn found(caller: &Caller<'_>, w: &World, query: &str, as_of: AsOf) -> Vec<Versioned> {
    candidates(caller, w, query, as_of)
        .await
        .into_iter()
        .map(|c| c.of)
        .collect()
}

async fn candidates(caller: &Caller<'_>, w: &World, query: &str, as_of: AsOf) -> Vec<Found> {
    let hits = branches::full_text(caller, w.tenant, query, as_of, 50)
        .await
        .unwrap();
    for (i, c) in hits.iter().enumerate() {
        assert_eq!(c.rank, i as i64 + 1, "ranks run from 1 in order");
    }
    hits
}

fn now() -> AsOf {
    AsOf::current(at(2024, 6, 1))
}

#[tokio::test]
async fn a_node_is_found_by_a_word_of_its_name() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let ada = w
        .node(
            "account",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "Ada Lovelace" }),
        )
        .await;

    let found = branches::full_text(&w.caller(), w.tenant, "lovelace", now(), 10)
        .await
        .unwrap();

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].of, Versioned::Node(ada));
    assert_eq!(found[0].rank, 1);
    assert!(found[0].value > 0.0);
}

#[tokio::test]
async fn the_score_is_bm25_over_the_scope() {
    // Two Nodes of two words each. For "alpha": N = 2, df = 1, so
    // idf = ln(1 + (2 - 1 + 0.5) / (1 + 0.5)) = ln 2; tf = 1 and the length is
    // the mean, so the word's part is 1 * 2.2 / (1 + 1.2) = 1. The score is ln 2.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let a = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "alpha beta" }),
        )
        .await;
    w.node(
        "company",
        e,
        ValidTime::UNKNOWN,
        json!({ "name": "gamma delta" }),
    )
    .await;

    let found = candidates(&w.caller(), &w, "Alpha", now()).await;

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].of, Versioned::Node(a));
    assert!(
        (found[0].value - std::f64::consts::LN_2).abs() < 1e-12,
        "score {} is not ln 2",
        found[0].value
    );
}

#[tokio::test]
async fn a_search_in_the_transaction_that_wrote_a_text_counts_it_in_the_scope() {
    // The counts change at commit, so a Search in the writing transaction
    // adds that transaction's own changes to them. The numbers are those of
    // the test above: N = 2 with the uncommitted text, df = 1, and the score
    // of "alpha" is ln 2. Counting the committed text alone, N would be 1.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    w.node(
        "company",
        e,
        ValidTime::UNKNOWN,
        json!({ "name": "gamma delta" }),
    )
    .await;

    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let (a, _) = tx
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "company".into(),
            },
            &Patch::new(
                e,
                ValidTime::UNKNOWN,
                values(json!({ "name": "alpha beta" })),
            ),
        )
        .await
        .unwrap();
    let results = tx
        .search(
            &gnomon::SearchRequest::text("alpha", now()).weights(branches::FULL_TEXT),
            10,
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();

    assert_eq!(results.len(), 1, "{results:?}");
    assert!(
        matches!(results[0].hit, gnomon::SearchHit::Version { of, .. } if of == Versioned::Node(a)),
        "{results:?}"
    );
    let score = results[0].full_text.as_ref().unwrap().value;
    assert!(
        (score - std::f64::consts::LN_2).abs() < 1e-12,
        "score {score} is not ln 2"
    );
}

#[tokio::test]
async fn only_what_a_kind_marks_as_searchable_is_indexed() {
    let w = World::new().await;
    searchable_kinds(&w).await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let customer = w
        .node(
            "customer",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "Northwind", "plan": "platinum", "code": "zx81" }),
        )
        .await;
    let partner = w
        .node(
            "partner",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "Contoso", "aliases": ["Contoso Ltd", "CTS"],
                    "plan": "bronze", "code": "qq42", "motto": "always shipping" }),
        )
        .await;
    // `account` marks nothing of its own, so its `plan` is not searched.
    w.node(
        "account",
        e,
        ValidTime::UNKNOWN,
        json!({ "name": "Fabrikam", "plan": "platinum" }),
    )
    .await;
    let acme = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let supplies = w
        .caller()
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "supplies".into(),
                source: customer,
                target: acme,
            },
            &Patch::new(
                e,
                ValidTime::UNKNOWN,
                values(json!({ "terms": "net thirty", "note": "hush" })),
            ),
        )
        .await
        .unwrap()
        .0;

    let caller = w.caller();
    // A property the Kind marks, inherited marks, the name and the Aliases.
    assert_eq!(
        found(&caller, &w, "platinum", now()).await,
        vec![Versioned::Node(customer)]
    );
    assert_eq!(
        found(&caller, &w, "bronze", now()).await,
        vec![Versioned::Node(partner)]
    );
    assert_eq!(
        found(&caller, &w, "shipping", now()).await,
        vec![Versioned::Node(partner)]
    );
    assert_eq!(
        found(&caller, &w, "cts", now()).await,
        vec![Versioned::Node(partner)]
    );
    assert_eq!(
        found(&caller, &w, "northwind", now()).await,
        vec![Versioned::Node(customer)]
    );
    assert_eq!(
        found(&caller, &w, "thirty", now()).await,
        vec![Versioned::Edge(supplies)]
    );
    // Properties no Kind marks.
    for word in ["zx81", "qq42", "hush"] {
        assert_eq!(found(&caller, &w, word, now()).await, vec![], "{word}");
    }
    // Property names are not text.
    assert_eq!(found(&caller, &w, "plan", now()).await, vec![]);
}

#[tokio::test]
async fn an_edge_version_is_found_by_its_sentence_once_one_is_stored() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let acct = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let acme = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let owns = w
        .edge(acct, acme, e, ValidTime::UNKNOWN, json!({ "share": 7 }))
        .await;
    let caller = w.caller();
    assert_eq!(found(&caller, &w, "holds", now()).await, vec![]);

    let version = w.current_edge_version(owns, at(2024, 6, 1)).await;
    w.store_sentence(version, "Ada holds seven percent of Acme")
        .await;

    let hits = candidates(&caller, &w, "holds percent", now()).await;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].of, Versioned::Edge(owns));
    assert_eq!(hits[0].version, version);
    // The Sentence is part of the Version's text with its Kind's marks, so a
    // word of the Sentence and a name find it and the Nodes alike.
    let acme_hits = found(&caller, &w, "acme", now()).await;
    assert!(acme_hits.contains(&Versioned::Edge(owns)));
    assert!(acme_hits.contains(&Versioned::Node(acme)));
}

/// The words of a Version's token rows, read past RLS.
async fn words_of(admin: &Client, version: uuid::Uuid) -> Vec<String> {
    admin
        .query_typed(
            "select token from gnomon.search_token where text_id = $1 order by 1",
            &[(&version, Type::UUID)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn a_batch_is_indexed_in_its_own_transaction_and_a_replaced_version_leaves_no_tokens() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let a = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "Initech" }),
        )
        .await;
    let b = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "Globex" }),
        )
        .await;
    let admin = w.db.admin().await;

    // One transaction writes three patches. The second write to `a` replaces
    // the Version the first opened, in place (ADR-0008).
    let f = w.episode(at(2024, 2, 1), None).await;
    let outcomes = w
        .caller()
        .write_nodes(
            w.tenant,
            &[
                (
                    a,
                    Patch::new(f, ValidTime::UNKNOWN, values(json!({ "name": "Initrode" }))),
                ),
                (
                    b,
                    Patch::new(
                        f,
                        ValidTime::UNKNOWN,
                        values(json!({ "name": "Globex Hooli" })),
                    ),
                ),
                (
                    a,
                    Patch::new(
                        f,
                        ValidTime::UNKNOWN,
                        values(json!({ "name": "Initech Penetrode" })),
                    ),
                ),
            ],
        )
        .await
        .unwrap();
    let caller = w.caller();
    assert_eq!(
        found(&caller, &w, "penetrode", now()).await,
        vec![Versioned::Node(a)]
    );
    assert_eq!(
        found(&caller, &w, "hooli", now()).await,
        vec![Versioned::Node(b)]
    );
    // The Version the batch replaced is gone with its words.
    assert_eq!(found(&caller, &w, "initrode", now()).await, vec![]);
    let replaced = outcomes[0].opened[0].0;
    assert!(!outcomes[2].opened.iter().any(|v| v.0 == replaced));
    assert_eq!(words_of(&admin, replaced).await, Vec::<String>::new());
    assert_eq!(
        words_of(&admin, outcomes[2].opened[0].0).await,
        vec!["initech", "penetrode"]
    );
    assert_search_counts_match_the_token_rows(&admin).await;

    // Inside the write's transaction the rows are there already, and a
    // rolled-back write leaves none.
    let mut client = w.db.login().await;
    let tx = w.raw(&mut client).await;
    tx.query_typed(
        "select * from gnomon.write_node($1, $2, $3, null, 'unknown', null, 'unknown', $4, null)",
        &[
            (&w.tenant.0, Type::UUID),
            (&b.0, Type::UUID),
            (&f.0, Type::UUID),
            (&json!({ "name": "Vandelay" }), Type::JSONB),
        ],
    )
    .await
    .unwrap();
    let seen: i64 = tx
        .query_typed(
            "select count(*) from gnomon.search_full_text($1, 'vandelay', $2, null, 10)",
            &[
                (&w.tenant.0, Type::UUID),
                (&at(2024, 6, 1), Type::TIMESTAMPTZ),
            ],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(seen, 1);
    tx.rollback().await.unwrap();
    assert_eq!(found(&caller, &w, "vandelay", now()).await, vec![]);
    assert_search_counts_match_the_token_rows(&admin).await;
}

#[tokio::test]
async fn results_honour_the_as_of_instants() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    // Valid from March to June 2024.
    let n = w
        .node(
            "company",
            e,
            ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
            json!({ "name": "Umbrella" }),
        )
        .await;
    let first = w.read(n, at(2024, 4, 1)).await.unwrap();
    // Renamed later, over the same Valid time.
    let f = w.episode(at(2024, 2, 1), None).await;
    let renamed_at = w
        .write(
            n,
            f,
            ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
            json!({ "name": "Tricell" }),
        )
        .await;
    let caller = w.caller();

    // Valid time: inside the Version's Valid time and outside it.
    assert_eq!(
        found(&caller, &w, "tricell", AsOf::current(at(2024, 4, 1))).await,
        vec![Versioned::Node(n)]
    );
    assert_eq!(
        found(&caller, &w, "tricell", AsOf::current(at(2024, 7, 1))).await,
        vec![]
    );
    assert_eq!(
        found(&caller, &w, "tricell", AsOf::current(at(2024, 2, 1))).await,
        vec![]
    );
    // Recorded time: the current belief no longer holds the first name, a
    // known-at before the rename does, and one before the first write holds
    // neither.
    assert_eq!(
        found(&caller, &w, "umbrella", AsOf::current(at(2024, 4, 1))).await,
        vec![]
    );
    let before_rename = AsOf::at(at(2024, 4, 1), first.recorded_from);
    let hits = candidates(&caller, &w, "umbrella", before_rename).await;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].version, first.id);
    assert_eq!(found(&caller, &w, "tricell", before_rename).await, vec![]);
    assert_eq!(
        found(&caller, &w, "tricell", AsOf::at(at(2024, 4, 1), renamed_at)).await,
        vec![Versioned::Node(n)]
    );
    let before_all = AsOf::at(
        at(2024, 4, 1),
        first.recorded_from - SignedDuration::from_secs(1),
    );
    assert_eq!(found(&caller, &w, "umbrella", before_all).await, vec![]);
}

#[tokio::test]
async fn results_include_a_versions_valid_from_and_exclude_its_valid_to() {
    // A query of one word is scored in one statement, and one of two words
    // by each word's token rows; each checks the Valid time of its results.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let n = w
        .node(
            "company",
            e,
            ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
            json!({ "name": "Umbrella Corporation" }),
        )
        .await;
    let caller = w.caller();
    for query in ["umbrella", "umbrella corporation"] {
        assert_eq!(
            found(&caller, &w, query, AsOf::current(at(2024, 3, 1))).await,
            vec![Versioned::Node(n)],
            "{query}"
        );
        assert_eq!(
            found(&caller, &w, query, AsOf::current(at(2024, 6, 1))).await,
            vec![],
            "{query}"
        );
    }
}

#[tokio::test]
async fn a_query_of_two_words_honours_the_as_of_instants() {
    // With fewer texts than the limit, a query of two words scores both from
    // their token rows and checks each text at the As-of instants after.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let n = w
        .node(
            "company",
            e,
            ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
            json!({ "name": "Umbrella Biotech" }),
        )
        .await;
    let first = w.read(n, at(2024, 4, 1)).await.unwrap();
    let renamed_at = w
        .write(
            n,
            e,
            ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
            json!({ "name": "Tricell Pharma" }),
        )
        .await;
    let caller = w.caller();
    let node = vec![Versioned::Node(n)];
    let found = async |query, as_of| found(&caller, &w, query, as_of).await;

    // Valid time: from its start, and not at its end or before its start.
    assert_eq!(
        found("tricell pharma", AsOf::current(at(2024, 3, 1))).await,
        node
    );
    assert_eq!(
        found("tricell pharma", AsOf::current(at(2024, 6, 1))).await,
        vec![]
    );
    assert_eq!(
        found("tricell pharma", AsOf::current(at(2024, 2, 1))).await,
        vec![]
    );
    // Recorded time: the first name from its start until the rename.
    assert_eq!(
        found(
            "umbrella biotech",
            AsOf::at(at(2024, 4, 1), first.recorded_from)
        )
        .await,
        node
    );
    assert_eq!(
        found("umbrella biotech", AsOf::at(at(2024, 4, 1), renamed_at)).await,
        vec![]
    );
    assert_eq!(
        found("umbrella biotech", AsOf::current(at(2024, 4, 1))).await,
        vec![]
    );
}

#[tokio::test]
async fn a_query_of_several_words_includes_a_texts_valid_from_and_excludes_its_valid_to() {
    // As below, the branch at a limit of 1 checks its best texts by the
    // rarer word at the As-of instants before it scores the other word. B
    // holds from March to June 2024 alone.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let c = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "rare common other" }),
        )
        .await;
    for i in 0..10 {
        w.node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": format!("common filler{i}") }),
        )
        .await;
    }
    let b = w
        .node(
            "company",
            e,
            ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
            json!({ "name": "rare rare common" }),
        )
        .await;
    let b = w.read(b, at(2024, 4, 1)).await.unwrap().id.0;
    let c = w.read(c, at(2024, 4, 1)).await.unwrap().id.0;
    let mut client = w.db.login().await;
    let tx = seeing_raw(&w, &mut client, &[SCOPE]).await;
    let best = async |valid_at| {
        let hits = support::bm25::ranked(
            &tx,
            support::bm25::BRANCH,
            w.tenant,
            "rare common",
            valid_at,
            None,
            1,
        )
        .await;
        assert_eq!(hits.len(), 1, "{hits:?}");
        hits[0].id
    };

    assert_eq!(best(at(2024, 3, 1)).await, b);
    assert_eq!(best(at(2024, 6, 1)).await, c);
    assert_eq!(best(at(2024, 2, 1)).await, c);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn a_query_of_several_words_includes_a_texts_recorded_from_and_excludes_its_recorded_to() {
    // At a limit of 1, two words, and more texts with the rarer word than
    // the limit, the branch takes its best texts by the rarer word's score
    // and checks them at the As-of instants before it scores the other word.
    // B says `rare` twice, so it scores above C, until a write renames it
    // and closes that Version. At a known-at of the Version's Recorded-time
    // start it is the best result, and at its end it is not found.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let c = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "rare common other" }),
        )
        .await;
    for i in 0..10 {
        w.node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": format!("common filler{i}") }),
        )
        .await;
    }
    let b = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "rare rare common" }),
        )
        .await;
    let first = w.read(b, at(2024, 6, 1)).await.unwrap();
    let renamed_at = w
        .write(b, e, ValidTime::UNKNOWN, json!({ "name": "common again" }))
        .await;
    // Search asks the branch for 100 at least, so the branch is called
    // directly.
    let mut client = w.db.login().await;
    let tx = seeing_raw(&w, &mut client, &[SCOPE]).await;
    let best = async |known_at| {
        let hits = support::bm25::ranked(
            &tx,
            support::bm25::BRANCH,
            w.tenant,
            "rare common",
            at(2024, 6, 1),
            Some(known_at),
            1,
        )
        .await;
        assert_eq!(hits.len(), 1, "{hits:?}");
        hits[0].id
    };

    assert_eq!(best(first.recorded_from).await, first.id.0);
    let current = w.read(c, at(2024, 6, 1)).await.unwrap();
    assert_eq!(best(renamed_at).await, current.id.0);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn a_version_written_in_the_same_session_is_found_before_any_embedding_exists() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    // One Store, one connection: the write commits, and the next call on the
    // same session finds it. Nothing has stored an embedding: no gnomon table
    // with a pgvector column holds a row.
    let caller = w.caller();
    let (n, _) = caller
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "company".into(),
            },
            &Patch::new(
                e,
                ValidTime::UNKNOWN,
                values(json!({ "name": "Cyberdyne" })),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        found(&caller, &w, "cyberdyne", now()).await,
        vec![Versioned::Node(n)]
    );
    let admin = w.db.admin().await;
    let vector_tables: Vec<String> = admin
        .query_typed(
            "select distinct c.relname::text from pg_attribute a
             join pg_class c on c.oid = a.attrelid
             join pg_namespace n on n.oid = c.relnamespace
             join pg_type t on t.oid = a.atttypid
             join pg_extension x on x.extname = 'vector' and t.typnamespace = x.extnamespace
             where n.nspname = 'gnomon' and c.relkind = 'r' and not a.attisdropped",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    for table in vector_tables {
        let rows: i64 = admin
            .query_typed(&format!("select count(*) from gnomon.{table}"), &[])
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(rows, 0, "gnomon.{table} holds an embedding");
    }
}

#[tokio::test]
async fn ranking_does_not_change_when_a_scope_outside_the_callers_set_gains_the_query_terms() {
    let w = World::new().await;
    // In the caller's Scope, "alpha" is rarer than "beta", so the Node that
    // says "alpha" ranks first for "alpha beta".
    let e = w.episode(at(2024, 1, 1), None).await;
    let alpha = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "alpha one" }),
        )
        .await;
    let beta = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "beta two" }),
        )
        .await;
    w.node(
        "company",
        e,
        ValidTime::UNKNOWN,
        json!({ "name": "beta three" }),
    )
    .await;
    let caller = w.caller();
    let before = candidates(&caller, &w, "alpha beta", now()).await;
    assert_eq!(before[0].of, Versioned::Node(alpha));
    assert!(before.iter().any(|c| c.of == Versioned::Node(beta)));

    // Another Scope of the Tenant gains many Versions that say "alpha",
    // longer ones and shorter ones, which would make "alpha" common and the
    // mean length different if its counts were summed in.
    let g = w
        .episode_in("billing", at(2024, 1, 1), "billing notes")
        .await;
    for i in 0..12 {
        let name = if i % 2 == 0 {
            "alpha"
        } else {
            "alpha alpha alpha and more words here"
        };
        w.node_in("billing", "company", g, json!({ "name": name }))
            .await;
    }

    let after = candidates(&caller, &w, "alpha beta", now()).await;
    assert_eq!(after, before, "the order and every score are unchanged");
    // A caller who sees both Scopes ranks with both, so the counts do differ.
    let both = candidates(&w.seeing(&[SCOPE, "billing"]), &w, "alpha beta", now()).await;
    let alpha_both = both
        .iter()
        .find(|c| c.of == Versioned::Node(alpha))
        .unwrap();
    assert!(alpha_both.value < before[0].value);
    assert_search_counts_match_the_token_rows(&w.db.admin().await).await;
}

/// The BM25 counts as stored, read past RLS.
async fn counts(admin: &Client) -> (Vec<String>, Vec<String>) {
    let frequencies = admin
        .query_typed(
            "select format('%s %s %s', scope, token, versions)
             from gnomon.search_token_frequency order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let lengths = admin
        .query_typed(
            "select format('%s %s %s', scope, versions, words)
             from gnomon.search_scope_length order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    (frequencies, lengths)
}

#[tokio::test]
async fn erasing_an_episode_removes_its_words_and_their_counts() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let hooli = w
        .node("company", f, ValidTime::UNKNOWN, json!({ "name": "Hooli" }))
        .await;
    let admin = w.db.admin().await;
    let before = counts(&admin).await;

    // E renames Hooli over part of its Valid time, which closes F's Version,
    // and describes a company of its own.
    let e = w.episode(at(2024, 2, 1), None).await;
    w.write(
        hooli,
        e,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        json!({ "name": "Hooli Xyzzy" }),
    )
    .await;
    let only_e = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Plugh" }))
        .await;
    let caller = w.caller();
    assert_eq!(
        found(&caller, &w, "xyzzy", AsOf::current(at(2024, 4, 1))).await,
        vec![Versioned::Node(hooli)]
    );
    assert_eq!(
        found(&caller, &w, "plugh", now()).await,
        vec![Versioned::Node(only_e)]
    );

    w.erase(e).await;

    // Nothing E said is found, at any known-at instant, and the counts are
    // what they were before E: its words are gone from them too.
    assert_eq!(
        found(&caller, &w, "xyzzy", AsOf::current(at(2024, 4, 1))).await,
        vec![]
    );
    assert_eq!(found(&caller, &w, "plugh", now()).await, vec![]);
    assert_eq!(counts(&admin).await, before);
    assert_search_counts_match_the_token_rows(&admin).await;
    // Hooli's Version from before E holds again, and is found by its name.
    let hits = candidates(&caller, &w, "hooli", AsOf::current(at(2024, 4, 1))).await;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].of, Versioned::Node(hooli));
    assert_eq!(
        hits[0].version,
        w.read(hooli, at(2024, 4, 1)).await.unwrap().id
    );
}

#[tokio::test]
async fn erasing_a_node_lowers_the_counts_of_a_scope_the_caller_cannot_see_and_an_erased_scope_leaves_none()
 {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let acct = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "name": "Wonka" }))
        .await;
    // HR's Edge joins the worker's account to an HR company. The worker
    // cannot see HR.
    let h = w.episode_in("hr", at(2024, 1, 1), "hr notes").await;
    let hr_company = w
        .node_in("hr", "company", h, json!({ "name": "Slugworth" }))
        .await;
    let hr_edge = w
        .edge_in("hr", acct, hr_company, h, json!({ "share": 3 }))
        .await;
    let hr_version = w.versions_of(&[hr_edge.0]).await[0];
    w.store_sentence_in("hr", hr_version, "Wonka holds three percent of Slugworth")
        .await;
    // Search reports the Edge only to a caller who also sees the account.
    let hr = w.seeing(&[SCOPE, "hr"]);
    assert_eq!(
        found(&hr, &w, "percent", now()).await,
        vec![Versioned::Edge(hr_edge)]
    );

    w.erase_node(acct).await;

    // The Edge went with the Node, and HR's counts no longer hold its words.
    assert_eq!(found(&hr, &w, "percent", now()).await, vec![]);
    let admin = w.db.admin().await;
    assert_search_counts_match_the_token_rows(&admin).await;
    let hr_counts: Vec<String> = counts(&admin)
        .await
        .0
        .into_iter()
        .filter(|c| c.starts_with("hr "))
        .collect();
    assert_eq!(hr_counts, vec!["hr slugworth 1"]);

    // Erasing a Scope leaves no count of it.
    w.erase_scope("hr").await;
    let (frequencies, lengths) = counts(&admin).await;
    assert!(
        frequencies.iter().all(|c| !c.starts_with("hr ")),
        "{frequencies:?}"
    );
    assert!(lengths.iter().all(|c| !c.starts_with("hr ")), "{lengths:?}");
    assert_search_counts_match_the_token_rows(&admin).await;
}

#[tokio::test]
async fn writers_in_one_scope_sharing_words_all_commit_and_the_counts_stay_exact() {
    // Four Stores, each on its own connection, write Nodes in the same Scope
    // at once. Every name shares words with the others, in a different
    // order, so their counts' rows are the same rows. The counts lock them in
    // the order of their keys, so the writers wait for each other and none
    // deadlocks. Nothing here measures time.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let words = ["amber", "basalt", "cobalt", "dolomite", "ember"];
    let mut writers = Vec::new();
    for i in 0..4usize {
        let url = w.db.login_url();
        let tenant = w.tenant;
        writers.push(tokio::spawn(async move {
            let store = gnomon::Store::connect(&url, &support::connect_options())
                .await
                .unwrap();
            let caller = store.as_worker(tenant, Scope::new(SCOPE), None);
            for j in 0..10usize {
                let mut name: Vec<&str> = words.to_vec();
                name.rotate_left((i + j) % words.len());
                if (i + j) % 2 == 1 {
                    name.reverse();
                }
                caller
                    .create_node(
                        &NewNode {
                            tenant: Some(tenant),
                            scope: Scope::new(SCOPE),
                            kind: "company".into(),
                        },
                        &Patch::new(
                            e,
                            ValidTime::UNKNOWN,
                            values(json!({ "name": format!("{} writer{i}", name.join(" ")) })),
                        ),
                    )
                    .await
                    .unwrap();
            }
        }));
    }
    for writer in writers {
        writer.await.unwrap();
    }
    let admin = w.db.admin().await;
    assert_search_counts_match_the_token_rows(&admin).await;
    let amber = found(&w.caller(), &w, "amber", now()).await;
    assert_eq!(amber.len(), 40);
}

/// Writes a Node's name in a raw transaction of the worker's, as the Store
/// writes one patch.
async fn write_name(
    tx: &tokio_postgres::Transaction<'_>,
    w: &World,
    episode: gnomon::EpisodeId,
    node: gnomon::NodeId,
    name: &str,
) -> Result<Vec<tokio_postgres::Row>, tokio_postgres::Error> {
    tx.query_typed(
        "select * from gnomon.write_node($1, $2, $3, null, 'unknown', null, 'unknown', $4, null)",
        &[
            (&w.tenant.0, Type::UUID),
            (&node.0, Type::UUID),
            (&episode.0, Type::UUID),
            (&json!({ "name": name }), Type::JSONB),
        ],
    )
    .await
}

/// Returns once any backend of the test's database waits on a lock.
async fn a_backend_waits_on_a_lock(admin: &Client) {
    loop {
        let waiting: i64 = admin
            .query_typed(
                "select count(*) from pg_stat_activity
                 where datname = current_database() and wait_event_type = 'Lock'",
                &[],
            )
            .await
            .unwrap()[0]
            .get(0);
        if waiting > 0 {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// Runs `statement` and fails as soon as any backend of the test's database
/// waits on a lock, as the stage tests watch a claim. It asserts no timing.
async fn without_waiting<T>(
    admin: &Client,
    statement: impl std::future::Future<Output = Result<T, tokio_postgres::Error>>,
) -> T {
    tokio::select! {
        done = statement => done.expect("the write succeeds"),
        _ = a_backend_waits_on_a_lock(admin) => panic!("a writer waited on another writer's lock"),
    }
}

#[tokio::test]
async fn two_writers_of_several_statements_in_one_scope_never_wait_on_each_others_counts() {
    // Each transaction writes two Nodes, one statement each, in the same
    // Scope, and the second Node of each says the first word of the other.
    // Counts changed statement by statement would lock the word's row and the
    // Scope's row until commit, so the two transactions would wait on each
    // other: a deadlock. The counts change at commit instead, in key order,
    // and no writer waits on the other.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut nodes = Vec::new();
    for _ in 0..4 {
        nodes.push(
            w.node("company", e, ValidTime::UNKNOWN, json!({ "name": "seed" }))
                .await,
        );
    }
    let admin = w.db.admin().await;
    let mut c1 = w.db.login().await;
    let mut c2 = w.db.login().await;
    let t1 = w.raw(&mut c1).await;
    let t2 = w.raw(&mut c2).await;
    without_waiting(&admin, write_name(&t1, &w, e, nodes[0], "xenon")).await;
    without_waiting(&admin, write_name(&t2, &w, e, nodes[1], "yttrium")).await;
    without_waiting(&admin, write_name(&t1, &w, e, nodes[2], "yttrium krypton")).await;
    without_waiting(&admin, write_name(&t2, &w, e, nodes[3], "xenon krypton")).await;
    t1.commit().await.unwrap();
    t2.commit().await.unwrap();

    assert_search_counts_match_the_token_rows(&admin).await;
    let caller = w.caller();
    assert_eq!(found(&caller, &w, "krypton", now()).await.len(), 2);
    assert_eq!(found(&caller, &w, "xenon", now()).await.len(), 2);
    assert_eq!(found(&caller, &w, "seed", now()).await, vec![]);
}

/// Stores `old` as the Sentence of an Edge Version between "Ada" and "Acme".
/// Then, in one transaction, replaces it with the one word "partner" and
/// names a new Node "Globex", and expects the commit to leave the Scope four
/// texts of one word each.
async fn replace_a_sentence_and_name_a_new_node(old: &str) {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let ada = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let acme = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let owns = w.edge_in(SCOPE, ada, acme, e, json!({ "share": 7 })).await;
    let version = w.versions_of(&[owns.0]).await[0];
    w.store_sentence_in(SCOPE, version, old).await;

    let mut client = w.db.login().await;
    let tx = w.raw(&mut client).await;
    tx.execute_typed(
        "select gnomon.store_sentence($1, $2, 'partner')",
        &[(&w.tenant.0, Type::UUID), (&version, Type::UUID)],
    )
    .await
    .unwrap();
    let globex = w.create_node_in_tx(&tx, SCOPE, "company").await;
    write_name(&tx, &w, e, globex, "Globex").await.unwrap();
    tx.commit().await.unwrap();

    let admin = w.db.admin().await;
    assert_eq!(counts(&admin).await.1, vec![format!("{SCOPE} 4 4")]);
    assert_search_counts_match_the_token_rows(&admin).await;
}

#[tokio::test]
async fn a_transaction_that_adds_a_text_and_removes_words_commits() {
    replace_a_sentence_and_name_a_new_node("Ada holds seven percent of Acme").await;
}

#[tokio::test]
async fn a_transaction_that_adds_a_text_and_no_words_commits() {
    replace_a_sentence_and_name_a_new_node("Ada owns").await;
}

#[tokio::test]
async fn two_first_writes_to_a_scope_both_commit_and_its_totals_are_exact() {
    // Neither transaction sees a totals row of the Scope, so each inserts
    // one. The first applies its counts early and stays open. The second then
    // commits: its insert meets the first's uncommitted row, waits for it and
    // adds to it. The two share no word, so no word's row makes the second
    // wait before it reaches the totals.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let admin = w.db.admin().await;
    assert_eq!(counts(&admin).await.1, Vec::<String>::new());

    let mut c1 = w.db.login().await;
    let mut c2 = w.db.login().await;
    let t1 = w.raw(&mut c1).await;
    let t2 = w.raw(&mut c2).await;
    let n1 = w.create_node_in_tx(&t1, SCOPE, "company").await;
    let n2 = w.create_node_in_tx(&t2, SCOPE, "company").await;
    write_name(&t1, &w, e, n1, "xenon").await.unwrap();
    write_name(&t2, &w, e, n2, "yttrium argon").await.unwrap();
    t1.batch_execute("set constraints gnomon.search_count_delta_apply immediate")
        .await
        .unwrap();

    let second = t2.commit();
    tokio::pin!(second);
    tokio::select! {
        _ = &mut second => panic!("the second writer did not wait for the first's totals row"),
        () = a_backend_waits_on_a_lock(&admin) => {}
    }
    t1.commit().await.unwrap();
    second.await.unwrap();

    assert_eq!(counts(&admin).await.1, vec![format!("{SCOPE} 2 3")]);
    assert_search_counts_match_the_token_rows(&admin).await;
}

/// Erases the one Episode behind the Scope's only text, "xenon", while
/// another transaction, which names a new Node `name`, has applied its counts
/// and not committed. Expects the Erasure to wait for that transaction and to
/// leave its text alone counted, a text of two words.
async fn erase_the_only_text_during_a_write(name: &str) {
    let w = World::new().await;
    let erased = w.episode(at(2024, 1, 1), None).await;
    let kept = w.episode(at(2024, 2, 1), None).await;
    w.node(
        "company",
        erased,
        ValidTime::UNKNOWN,
        json!({ "name": "xenon" }),
    )
    .await;
    let admin = w.db.admin().await;

    let mut c1 = w.db.login().await;
    let mut c2 = w.db.login().await;
    let erasure = w.raw(&mut c1).await;
    let writer = w.raw(&mut c2).await;
    erasure
        .query_typed(
            "select gnomon.erase_episode($1, $2)",
            &[(&w.tenant.0, Type::UUID), (&erased.0, Type::UUID)],
        )
        .await
        .unwrap();
    let node = w.create_node_in_tx(&writer, SCOPE, "company").await;
    write_name(&writer, &w, kept, node, name).await.unwrap();
    writer
        .batch_execute("set constraints gnomon.search_count_delta_apply immediate")
        .await
        .unwrap();

    let commit = erasure.commit();
    tokio::pin!(commit);
    tokio::select! {
        _ = &mut commit => panic!("the Erasure did not wait for the writer's counts"),
        () = a_backend_waits_on_a_lock(&admin) => {}
    }
    writer.commit().await.unwrap();
    commit.await.unwrap();

    assert_eq!(counts(&admin).await.1, vec![format!("{SCOPE} 1 2")]);
    assert_search_counts_match_the_token_rows(&admin).await;
}

#[tokio::test]
async fn erasing_a_scopes_only_text_keeps_the_totals_of_a_concurrent_write() {
    // The two texts share no word, so no word's row makes the Erasure wait
    // before it reaches the totals.
    erase_the_only_text_during_a_write("yttrium argon").await;
}

#[tokio::test]
async fn erasing_a_words_only_text_keeps_the_count_of_a_concurrent_write() {
    // Both texts say "xenon", so the Erasure waits at that word's row.
    erase_the_only_text_during_a_write("xenon argon").await;
}

/// An Edge of `scope` between two new Nodes, with the Sentence `sentence`.
/// Returns its Version.
async fn edge_saying(w: &World, scope: &str, sentence: &str) -> uuid::Uuid {
    let e = w.episode_in(scope, at(2024, 1, 1), "an Episode").await;
    let ada = w
        .node_in(scope, "account", e, json!({ "name": "Ada" }))
        .await;
    let acme = w
        .node_in(scope, "company", e, json!({ "name": "Acme" }))
        .await;
    let owns = w.edge_in(scope, ada, acme, e, json!({ "share": 7 })).await;
    let version = w.versions_of(&[owns.0]).await[0];
    w.store_sentence_in(scope, version, sentence).await;
    version
}

async fn replace_sentence(
    tx: &tokio_postgres::Transaction<'_>,
    w: &World,
    version: uuid::Uuid,
    sentence: &str,
) {
    tx.execute_typed(
        "select gnomon.store_sentence($1, $2, $3)",
        &[
            (&w.tenant.0, Type::UUID),
            (&version, Type::UUID),
            (&sentence, Type::TEXT),
        ],
    )
    .await
    .unwrap();
}

/// Commits `writer`, and fails as soon as any backend waits on a lock.
async fn commit_without_waiting(admin: &Client, writer: tokio_postgres::Transaction<'_>) {
    tokio::select! {
        done = writer.commit() => done.unwrap(),
        () = a_backend_waits_on_a_lock(admin) => {
            panic!("the commit waited for a count row it did not need")
        }
    }
}

#[tokio::test]
async fn a_commit_that_removes_a_word_locks_that_words_count_in_its_scope_alone() {
    // A first writer applies its counts and stays open, holding the count
    // rows of `yttrium` in one Scope and of `xenon` in the other. A second
    // writer that removes `xenon` from the first Scope, and changes the
    // other Scope too, locks and changes only `xenon`'s row of the first
    // Scope at its commit, so it waits for neither. Every Sentence is
    // replaced by one of one word, so no commit changes a Scope's totals
    // row. The other Scope says `xenon` twice, so its count stays above zero.
    let w = World::new().await;
    let held_here = edge_saying(&w, SCOPE, "yttrium").await;
    let held_there = edge_saying(&w, "billing", "xenon").await;
    edge_saying(&w, "billing", "xenon").await;
    let removed = edge_saying(&w, SCOPE, "xenon").await;
    let changed_there = edge_saying(&w, "billing", "neon").await;
    let admin = w.db.admin().await;
    let scopes = [SCOPE, "billing"];

    let mut c1 = w.db.login().await;
    let mut c2 = w.db.login().await;
    let holder = seeing_raw(&w, &mut c1, &scopes).await;
    replace_sentence(&holder, &w, held_here, "krypton").await;
    replace_sentence(&holder, &w, held_there, "krypton").await;
    holder
        .batch_execute("set constraints gnomon.search_count_delta_apply immediate")
        .await
        .unwrap();
    let writer = seeing_raw(&w, &mut c2, &scopes).await;
    replace_sentence(&writer, &w, removed, "argon").await;
    replace_sentence(&writer, &w, changed_there, "radon").await;
    commit_without_waiting(&admin, writer).await;
    holder.commit().await.unwrap();

    assert_search_counts_match_the_token_rows(&admin).await;
}

#[tokio::test]
async fn a_commit_whose_changes_to_a_word_and_a_scope_net_to_zero_locks_neither_row() {
    // The first writer adds a word to the Scope and `xenon` to a text, and
    // holds the Scope's totals row and `xenon`'s row. The second writer's
    // Sentence keeps `xenon` and swaps its other word, so its changes to
    // `xenon`'s count and to the Scope's totals are zero, and its commit
    // leaves both rows alone.
    let w = World::new().await;
    let held = edge_saying(&w, SCOPE, "neon").await;
    let kept = edge_saying(&w, SCOPE, "xenon alpha").await;
    let admin = w.db.admin().await;

    let mut c1 = w.db.login().await;
    let mut c2 = w.db.login().await;
    let holder = seeing_raw(&w, &mut c1, &[SCOPE]).await;
    replace_sentence(&holder, &w, held, "xenon two").await;
    holder
        .batch_execute("set constraints gnomon.search_count_delta_apply immediate")
        .await
        .unwrap();
    let writer = seeing_raw(&w, &mut c2, &[SCOPE]).await;
    replace_sentence(&writer, &w, kept, "xenon beta").await;
    commit_without_waiting(&admin, writer).await;
    holder.commit().await.unwrap();

    assert_search_counts_match_the_token_rows(&admin).await;
    let (frequencies, _) = counts(&admin).await;
    assert!(
        frequencies.contains(&format!("{SCOPE} xenon 2")),
        "{frequencies:?}"
    );
}

#[tokio::test]
async fn a_commit_that_removes_a_text_locks_the_totals_of_its_scope_alone() {
    // The first writer adds a word to the other Scope and holds that Scope's
    // totals row. The second erases the first Scope's one text, which locks
    // that Scope's totals row before it lowers them, and swaps a Sentence of
    // the other Scope with no change to its totals. It waits for nothing.
    let w = World::new().await;
    let held = edge_saying(&w, "billing", "argon").await;
    let changed_there = edge_saying(&w, "billing", "neon").await;
    let e = w.episode_in(SCOPE, at(2024, 1, 1), "an Episode").await;
    let erased = w
        .node_in(SCOPE, "company", e, json!({ "name": "Solo" }))
        .await;
    let admin = w.db.admin().await;

    let mut c1 = w.db.login().await;
    let mut c2 = w.db.login().await;
    let holder = seeing_raw(&w, &mut c1, &["billing"]).await;
    replace_sentence(&holder, &w, held, "argon two").await;
    holder
        .batch_execute("set constraints gnomon.search_count_delta_apply immediate")
        .await
        .unwrap();
    // The worker of both Scopes, which may erase.
    let writer = c2.transaction().await.unwrap();
    writer
        .batch_execute("set local role gnomon_worker")
        .await
        .unwrap();
    let claims = json!({
        "role": "gnomon_worker",
        "app_metadata": { "tenant_id": w.tenant.0.to_string(), "scopes": [SCOPE, "billing"] }
    });
    writer
        .query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&claims.to_string(), Type::TEXT)],
        )
        .await
        .unwrap();
    writer
        .query_typed(
            "select * from gnomon.erase_node($1, $2)",
            &[(&w.tenant.0, Type::UUID), (&erased.0, Type::UUID)],
        )
        .await
        .unwrap();
    replace_sentence(&writer, &w, changed_there, "radon").await;
    commit_without_waiting(&admin, writer).await;
    holder.commit().await.unwrap();

    assert_search_counts_match_the_token_rows(&admin).await;
    assert!(found(&w.caller(), &w, "solo", now()).await.is_empty());
}

#[tokio::test]
async fn a_direct_call_of_the_full_text_branch_with_no_limit_or_one_below_1_is_refused() {
    // Search refuses such a limit before it calls the branch, but a caller
    // may call the branch itself, and only the branch's own check refuses it
    // then. Without it, no limit would return every match.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    w.node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let mut client = w.db.login().await;
    for limit in [None, Some(0), Some(-1)] {
        let tx = w.raw(&mut client).await;
        let refused = tx
            .query_typed(
                "select id from gnomon.search_full_text($1, 'acme', $2, null, $3)",
                &[
                    (&w.tenant.0, Type::UUID),
                    (&at(2024, 6, 1), Type::TIMESTAMPTZ),
                    (&limit, Type::INT4),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(
            refused.code().map(|c| c.code()),
            Some("22023"),
            "limit {limit:?}: {refused:?}"
        );
        tx.rollback().await.unwrap();
    }
}

// ---- query plans (#122) ----
//
// Under RLS the planner can misjudge row counts, so a join of the rows a
// function computed to a table can become a scan of the whole table after
// `analyze` or for another query (ADR-0010). Each test below counts one
// table's reads in one call, at the default settings and with nested loops
// off, and asserts no time.

/// The reads of `table` one full-text branch call for `query` makes under
/// each plan setting, and how many results it returns, at a limit of 10.
async fn branch_reads(
    w: &World,
    table: &str,
    query: &str,
) -> Vec<(&'static str, support::texts::Reads, i64)> {
    support::texts::reads_of_call(
        w,
        table,
        "select count(*) from gnomon.search_full_text($1, $2, $3, null, 10)",
        &[
            (&w.tenant.0, Type::UUID),
            (&query, Type::TEXT),
            (&at(2024, 6, 1), Type::TIMESTAMPTZ),
        ],
    )
    .await
}

#[tokio::test]
async fn the_full_text_branch_looks_up_scored_texts_by_key_best_first_and_stops_at_the_limit() {
    // 200 Versions and 200 Summaries hold `alpha3`, all visible and all
    // scored alike. The lookup must take them in score order and stop at the
    // tenth visible one, reading no other search text.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    for (setting, r, found) in branch_reads(&w, "gnomon.search_text", "alpha3").await {
        assert_eq!(found, 10, "with {setting:?}");
        assert_eq!(
            (r.sequential_scans, r.index_scans, r.rows_fetched),
            (0, 10, 10),
            "with {setting:?}, the branch read gnomon.search_text by {r:?}, where 10 lookups by \
             key of one row each are the plan; {} search texts are visible",
            2 * support::texts::PLAN_NODES
        );
    }
}

#[tokio::test]
async fn the_full_text_branch_reads_a_commoner_words_token_rows_only_by_key_for_its_best_texts() {
    // `alpha3` has 400 token rows, 200 of Versions and 200 of Summaries,
    // `beta7` 10 of Versions and `gamma7` 10 of Summaries, among 24,000, and
    // no text holds `alpha3` with either. Max-score (#87) scores the rarer
    // word from its 10 token rows. Its 10 texts, fewer than the 40 it scores
    // whole at a limit of 10, are visible, and their lowest score, `beta7`'s
    // idf of ln 761.05 = 6.635, is above `alpha3`'s bound, ln 19.98 * 2.2 =
    // 6.588. So the branch looks
    // up `alpha3` by key in each of those 10 texts, finds it in none, and
    // reads no other token row.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    for query in ["alpha3 beta7", "alpha3 gamma7"] {
        for (setting, r, found) in branch_reads(&w, "gnomon.search_token", query).await {
            assert_eq!(found, 10, "with {setting:?}");
            assert_eq!(
                (r.sequential_scans, r.index_scans, r.index_entries),
                (0, 11, 10),
                "with {setting:?}, the branch read gnomon.search_token for {query:?} by {r:?}, \
                 where one lookup of the rarer word's 10 token rows and one lookup by key of \
                 the commoner word in each of its 10 texts are the plan"
            );
        }
    }
}

#[tokio::test]
async fn the_full_text_branch_reads_only_the_token_rows_of_the_query_words() {
    // `alpha3` and `alpha4` have 400 token rows each, among 24,000, and no
    // text holds both. The best 40 texts of `alpha3`, four times the limit,
    // score its idf, ln 19.98 = 2.995, below `alpha4`'s bound, 6.588, so
    // max-score (#87) cannot leave `alpha4`'s rows unread. It looks `alpha4`
    // up in those 40 texts, and then reads both words' 800 token rows by
    // key. It reads no row of another word.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    for (setting, r, found) in branch_reads(&w, "gnomon.search_token", "alpha3 alpha4").await {
        assert_eq!(found, 10, "with {setting:?}");
        assert_eq!(
            (r.sequential_scans, r.index_scans, r.index_entries),
            (0, 43, 1_200),
            "with {setting:?}, the branch read gnomon.search_token by {r:?}, where `alpha3`'s \
             400 token rows, 40 lookups by key of `alpha4`, and then the 800 rows of both are \
             the plan"
        );
    }
}

#[tokio::test]
async fn a_query_of_two_words_reads_search_texts_and_sources_only_by_key() {
    // For `alpha3 beta7`, max-score (#87) looks up the 10 texts of `beta7`,
    // fewer than the 40 it scores whole, and they are the result, so the
    // texts are read once each. For `alpha3 alpha4` it looks up the best 40
    // texts of `alpha3`, cannot prune, scores both words from their token
    // rows, and then looks up the best texts until 10 are visible: 50
    // lookups in all. Either way, the source of each result is read by key.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    for (query, lookups) in [("alpha3 beta7", 10), ("alpha3 alpha4", 50)] {
        for (setting, r, found) in branch_reads(&w, "gnomon.search_text", query).await {
            assert_eq!(found, 10, "with {setting:?}");
            assert_eq!(
                (r.sequential_scans, r.index_scans, r.rows_fetched),
                (0, lookups, lookups),
                "with {setting:?}, the branch read gnomon.search_text for {query:?} by {r:?}, \
                 where {lookups} lookups by key of one row each are the plan"
            );
        }
        for table in ["gnomon.version", "gnomon.summary"] {
            for (setting, r, _) in branch_reads(&w, table, query).await {
                assert!(
                    r.sequential_scans == 0 && r.index_entries <= 10 && r.rows_fetched <= 10,
                    "with {setting:?}, the branch read {table} for {query:?} by {r:?}, where at \
                     most 10 lookups by key of one row each are the plan"
                );
            }
        }
    }
}

#[tokio::test]
async fn the_full_text_branch_reads_the_source_of_each_result_by_key() {
    // `beta7` is in 10 Versions and `gamma7` in 10 Summaries, so each query
    // returns 10 results of one source. The branch must look up the source
    // of each by key, and read no other row of that table.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    for (query, table) in [("beta7", "gnomon.version"), ("gamma7", "gnomon.summary")] {
        for (setting, r, found) in branch_reads(&w, table, query).await {
            assert_eq!(found, 10, "with {setting:?}");
            assert!(
                r.sequential_scans == 0 && r.index_entries == 10 && r.rows_fetched <= 10,
                "with {setting:?}, the branch read {table} for {query:?} by {r:?}, where 10 \
                 lookups by key of one row each are the plan"
            );
        }
    }
}

#[tokio::test]
async fn the_full_text_branch_reads_only_its_transactions_count_changes_of_the_query_words() {
    // The caller's transaction has changed the counts of 5,000 words and of
    // its Scope. A call in it must read the changes of its two query words
    // by key, and those of the Scope once. The rows are inserted as the
    // superuser in the caller's transaction, whose mark they carry.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    let mut client = w.db.admin().await;
    for setting in support::texts::PLAN_SETTINGS {
        let tx = client.transaction().await.unwrap();
        tx.batch_execute("set constraints all deferred")
            .await
            .unwrap();
        tx.execute_typed(
            "insert into gnomon.search_count_delta (tenant_id, scope, token, versions, words)
             select $1, $2, t, 1, 0
             from (select 'word' || i as t from generate_series(1, 4998) i
                   union all values ('alpha3'), ('beta7'), (null)) x",
            &[(&w.tenant.0, Type::UUID), (&SCOPE, Type::TEXT)],
        )
        .await
        .unwrap();
        tx.batch_execute(&format!(
            "analyze gnomon.search_count_delta; set local role gnomon_worker; {setting}"
        ))
        .await
        .unwrap();
        tx.query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&w.claims(), Type::TEXT)],
        )
        .await
        .unwrap();
        let before = support::texts::reads(&tx, "gnomon.search_count_delta").await;
        let found: i64 = tx
            .query_typed(
                "select count(*) from gnomon.search_full_text($1, 'alpha3 beta7', $2, null, 10)",
                &[
                    (&w.tenant.0, Type::UUID),
                    (&at(2024, 6, 1), Type::TIMESTAMPTZ),
                ],
            )
            .await
            .unwrap()[0]
            .get(0);
        let r = support::texts::reads(&tx, "gnomon.search_count_delta").await - before;
        tx.rollback().await.unwrap();
        assert_eq!(found, 10, "with {setting:?}");
        assert_eq!(
            (r.sequential_scans, r.index_scans, r.index_entries),
            (0, 3, 3),
            "with {setting:?}, the branch read gnomon.search_count_delta by {r:?}, where one \
             lookup by key of the Scope's change and of each query word's is the plan"
        );
    }
}

#[tokio::test]
async fn the_full_text_half_of_resolution_reads_only_its_transactions_count_changes_of_the_mention_words()
 {
    // As for Search above: the caller's transaction has changed the counts of
    // 5,000 words and of its Scope, and a Resolution in it must read the
    // changes of its two mention words by key, and those of the Scope once,
    // not every change of the Tenant. The rows are inserted as the superuser
    // in the caller's transaction, whose mark they carry.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    let mut client = w.db.admin().await;
    for setting in support::texts::PLAN_SETTINGS {
        let tx = client.transaction().await.unwrap();
        tx.batch_execute("set constraints all deferred")
            .await
            .unwrap();
        tx.execute_typed(
            "insert into gnomon.search_count_delta (tenant_id, scope, token, versions, words)
             select $1, $2, t, 1, 0
             from (select 'word' || i as t from generate_series(1, 4998) i
                   union all values ('alpha3'), ('beta7'), (null)) x",
            &[(&w.tenant.0, Type::UUID), (&SCOPE, Type::TEXT)],
        )
        .await
        .unwrap();
        tx.batch_execute(&format!(
            "analyze gnomon.search_count_delta; set local role gnomon_worker; {setting}"
        ))
        .await
        .unwrap();
        tx.query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&w.claims(), Type::TEXT)],
        )
        .await
        .unwrap();
        let before = support::texts::reads(&tx, "gnomon.search_count_delta").await;
        let found: i64 = tx
            .query_typed(
                "select count(*) from gnomon.resolve_full_text($1, 'alpha3 beta7', null, 10)",
                &[(&w.tenant.0, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
        let r = support::texts::reads(&tx, "gnomon.search_count_delta").await - before;
        tx.rollback().await.unwrap();
        assert_eq!(found, 10, "with {setting:?}");
        assert_eq!(
            (r.sequential_scans, r.index_scans, r.index_entries),
            (0, 3, 3),
            "with {setting:?}, the half read gnomon.search_count_delta by {r:?}, where one \
             lookup by key of the Scope's change and of each mention word's is the plan"
        );
    }
}

#[tokio::test]
async fn the_full_text_branch_reads_only_the_counts_of_the_query_words() {
    // Each query word has one count in the Scope, among the 8,820 words the
    // texts hold. The counts of no other word may be read. The Summaries'
    // counts update those of the Versions, so the table is vacuumed first,
    // and no index entry of an old row version is left to read.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    support::texts::vacuum_until_clean(&w.db, "gnomon.search_token_frequency").await;
    for (setting, r, found) in
        branch_reads(&w, "gnomon.search_token_frequency", "alpha3 beta7").await
    {
        assert_eq!(found, 10, "with {setting:?}");
        assert!(
            r.sequential_scans == 0 && r.index_entries == 2 && r.rows_fetched <= 2,
            "with {setting:?}, the branch read gnomon.search_token_frequency by {r:?}, where \
             the counts of the two query words, read by key, are the plan"
        );
    }
}

#[tokio::test]
async fn the_full_text_half_of_resolution_reads_only_the_counts_of_the_mention_words() {
    // As for Search above: each mention word has one count in the Scope, among
    // the 8,820 words the texts hold, and the counts of no other word may be
    // read. The table is vacuumed first, so no index entry of an old row
    // version is left to read.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    support::texts::vacuum_until_clean(&w.db, "gnomon.search_token_frequency").await;
    let reads = support::texts::reads_of_call(
        &w,
        "gnomon.search_token_frequency",
        "select count(*) from gnomon.resolve_full_text($1, 'alpha3 beta7', null, 10)",
        &[(&w.tenant.0, Type::UUID)],
    )
    .await;
    for (setting, r, found) in reads {
        assert_eq!(found, 10, "with {setting:?}");
        assert!(
            r.sequential_scans == 0 && r.index_entries == 2 && r.rows_fetched <= 2,
            "with {setting:?}, the half read gnomon.search_token_frequency by {r:?}, where the \
             counts of the two mention words, read by key, are the plan"
        );
    }
}

// ---- max-score and the cutoff (#87) ----
//
// The branch is compared with unpruned BM25, `support::bm25`, kept for tests
// only. The calls go straight to the branch's SQL function, at limits of 10,
// as the performance suite's branch-alone calls ask, and 100, the least
// `gnomon.search` asks the branch for.

/// A raw transaction as an end user of the Tenant who sees `scopes`.
async fn seeing_raw<'c>(
    w: &World,
    client: &'c mut Client,
    scopes: &[&str],
) -> tokio_postgres::Transaction<'c> {
    let tx = client.transaction().await.unwrap();
    tx.batch_execute("set local role authenticated")
        .await
        .unwrap();
    let claims = json!({
        "role": "authenticated",
        "app_metadata": { "tenant_id": w.tenant.0.to_string(), "scopes": scopes }
    });
    tx.query_typed(
        "select set_config('request.jwt.claims', $1, true)",
        &[(&claims.to_string(), Type::TEXT)],
    )
    .await
    .unwrap();
    tx
}

/// A word of a vocabulary of 300, drawn with weight 1/rank: `v1`, the
/// commonest, is in about three texts of four of 8 words, and most words
/// are in a few texts.
fn zipf_word(rng: &mut support::vectors::Rng) -> String {
    const WORDS: usize = 300;
    let total: f64 = (1..=WORDS).map(|r| 1.0 / r as f64).sum();
    let mut u = rng.uniform() * total;
    for r in 1..=WORDS {
        u -= 1.0 / r as f64;
        if u <= 0.0 {
            return format!("v{r}");
        }
    }
    format!("v{WORDS}")
}

/// `n` distinct words of that vocabulary.
fn zipf_text(rng: &mut support::vectors::Rng, n: usize) -> String {
    let mut words: Vec<String> = vec![];
    while words.len() < n {
        let w = zipf_word(rng);
        if !words.contains(&w) {
            words.push(w);
        }
    }
    words.join(" ")
}

/// The known-at instant of the past reads below: every third Version and
/// Summary is recorded only after it.
fn before_some() -> jiff::Timestamp {
    at(2024, 6, 1)
}

#[tokio::test]
async fn the_branch_matches_unpruned_bm25_in_ids_scores_and_order() {
    // 3,000 Nodes whose names hold 4 to 12 words of the vocabulary above,
    // and a Summary of every third Node, of 6 to 20. Every third Version and
    // Summary is recorded in 2025, so a read known at 2024-06-01 cannot see
    // it, and some of the best texts of a word are not visible then. The
    // queries mix rare words (`v150` to `v300`), mid words (`v20` to `v60`)
    // and common ones (`v1` to `v8`), as the performance suite's classes do.
    let w = World::new().await;
    let mut rng = support::vectors::Rng::new(87);
    let names: Vec<String> = (0..3_000)
        .map(|_| {
            let n = 4 + rng.below(9);
            zipf_text(&mut rng, n)
        })
        .collect();
    let summaries: Vec<Option<String>> = (0..3_000)
        .map(|i| {
            let n = 6 + rng.below(15);
            (i % 3 == 0).then(|| zipf_text(&mut rng, n))
        })
        .collect();
    let loaded = support::texts::load(&w.db, w.tenant, SCOPE, &names, &summaries).await;
    let admin = w.db.admin().await;
    support::bm25::install(&admin).await;
    let late: Vec<uuid::Uuid> = loaded.iter().step_by(3).map(|l| l.version).collect();
    admin
        .batch_execute("set session_replication_role = replica")
        .await
        .unwrap();
    for table in ["gnomon.version", "gnomon.search_text"] {
        admin
            .execute_typed(
                &format!("update {table} set recorded_from = '2025-01-01' where id = any($1)"),
                &[(&late, Type::UUID_ARRAY)],
            )
            .await
            .unwrap();
    }
    admin
        .batch_execute(
            "update gnomon.summary set recorded_from = '2025-01-01'
             where id in (select id from gnomon.summary order by id limit 334);
             update gnomon.search_text t set recorded_from = s.recorded_from
             from gnomon.summary s
             where t.summary_id = s.id and s.recorded_from = '2025-01-01';
             set session_replication_role = origin",
        )
        .await
        .unwrap();

    let word = |rng: &mut support::vectors::Rng, from: usize, to: usize| {
        format!("v{}", from + rng.below(to - from + 1))
    };
    let mut queries = vec![];
    for _ in 0..12 {
        let r = &mut rng;
        let (rare, mid) = (word(r, 150, 300), word(r, 20, 60));
        let (c1, c2, c3) = (word(r, 1, 8), word(r, 1, 8), word(r, 1, 8));
        queries.extend([
            format!("{rare} {c1} {c2}"),
            format!("{mid} {c1}"),
            format!("{c1} {mid} {c2} {c3} {rare}"),
            format!("{c1} {c2} {c3}"),
            format!("{mid} {} {c1}", word(r, 20, 60)),
            format!("{mid} {}", word(r, 9, 19)),
        ]);
    }

    let mut client = w.db.login().await;
    let tx = w.raw(&mut client).await;
    let mut compared = 0;
    for query in &queries {
        for limit in [10, 100] {
            for known_at in [None, Some(before_some())] {
                let valid_at = at(2024, 6, 1);
                let got = support::bm25::ranked(
                    &tx,
                    support::bm25::BRANCH,
                    w.tenant,
                    query,
                    valid_at,
                    known_at,
                    limit,
                )
                .await;
                let expected = support::bm25::ranked(
                    &tx,
                    support::bm25::UNPRUNED,
                    w.tenant,
                    query,
                    valid_at,
                    known_at,
                    limit,
                )
                .await;
                assert!(!expected.is_empty(), "{query:?} finds nothing");
                assert_eq!(
                    got, expected,
                    "{query:?} at a limit of {limit}, known at {known_at:?}: the branch's IDs, \
                     scores and order are unpruned BM25's"
                );
                compared += 1;
            }
        }
    }
    assert_eq!(compared, 288);
}

/// Loads the cutoff tests' texts. In `w`'s Scope: 5 Nodes named `r c a<i>`
/// and 35 named `c a<i>`. In `billing`, which the Scope's worker cannot
/// read: 20,500 Nodes, the first 15,000 named `c e b<i>` and the others
/// `c b<i>`. So `c` has 20,540 token rows for a caller who sees both Scopes,
/// more than the branch reads before the cutoff (M), and 40 for one who sees
/// only the first.
async fn load_cutoff_texts(w: &World) {
    let names: Vec<String> = (0..40)
        .map(|i| {
            if i < 5 {
                format!("r c a{i}")
            } else {
                format!("c a{i}")
            }
        })
        .collect();
    let none = vec![None; names.len()];
    support::texts::load(&w.db, w.tenant, SCOPE, &names, &none).await;
    let names: Vec<String> = (0..20_500)
        .map(|i| {
            if i < 15_000 {
                format!("c e b{i}")
            } else {
                format!("c b{i}")
            }
        })
        .collect();
    let none = vec![None; names.len()];
    support::texts::load(&w.db, w.tenant, "billing", &names, &none).await;
    support::bm25::install(&w.db.admin().await).await;
}

/// The IDs of ranked texts.
fn ids(ranked: &[support::bm25::Ranked]) -> Vec<uuid::Uuid> {
    ranked.iter().map(|r| r.id).collect()
}

#[tokio::test]
async fn the_cutoff_leaves_out_a_word_in_more_than_x_of_the_texts_and_counts_only_the_callers_scopes()
 {
    let w = World::new().await;
    load_cutoff_texts(&w).await;
    let mut client = w.db.login().await;
    let valid_at = at(2024, 6, 1);
    let ranked = async |tx: &tokio_postgres::Transaction<'_>, function, query| {
        support::bm25::ranked(tx, function, w.tenant, query, valid_at, None, 10).await
    };
    use support::bm25::{BRANCH, UNPRUNED};

    // A caller who sees only the first Scope: `r` is in 5 texts, fewer than
    // the limit, so max-score has no threshold, and both words' 45 token
    // rows are read. That is unpruned BM25, whatever `billing` holds.
    let tx = seeing_raw(&w, &mut client, &[SCOPE]).await;
    let got = ranked(&tx, BRANCH, "r c").await;
    assert_eq!(got.len(), 10);
    assert_eq!(got, ranked(&tx, UNPRUNED, "r c").await);
    tx.rollback().await.unwrap();

    // A caller who sees both: reading `c` too would take 20,545 token rows,
    // more than M, and `c` is in all 20,540 texts, more than X (10%). So it
    // is left out, and `r` alone is scored.
    let tx = seeing_raw(&w, &mut client, &[SCOPE, "billing"]).await;
    let got = ranked(&tx, BRANCH, "r c").await;
    assert_eq!(got.len(), 5, "only the texts that hold `r`: {got:?}");
    assert_eq!(got, ranked(&tx, UNPRUNED, "r").await);
    let unpruned = ranked(&tx, UNPRUNED, "r c").await;
    assert_eq!(
        support::bm25::recall(&ids(&got), &ids(&unpruned)),
        0.5,
        "the 5 texts of `r` lead unpruned BM25's 10 too"
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn the_cutoff_keeps_the_rarest_word_when_every_word_is_in_more_than_x_of_the_texts() {
    // For a caller who sees both Scopes, `e` is in 15,000 of the 20,540
    // texts and `c` in all of them. Reading `e`'s 15,000 token rows alone
    // is more than M, 12,000. Both words are in more than X of the texts,
    // so the rarer, `e`, is kept, and scored whole as a query of one word.
    let w = World::new().await;
    load_cutoff_texts(&w).await;
    let mut client = w.db.login().await;
    let tx = seeing_raw(&w, &mut client, &[SCOPE, "billing"]).await;
    let valid_at = at(2024, 6, 1);
    let got = support::bm25::ranked(
        &tx,
        support::bm25::BRANCH,
        w.tenant,
        "c e",
        valid_at,
        None,
        10,
    )
    .await;
    let rarest = support::bm25::ranked(
        &tx,
        support::bm25::UNPRUNED,
        w.tenant,
        "e",
        valid_at,
        None,
        10,
    )
    .await;
    let both = support::bm25::ranked(
        &tx,
        support::bm25::UNPRUNED,
        w.tenant,
        "c e",
        valid_at,
        None,
        10,
    )
    .await;
    assert_eq!(got.len(), 10);
    assert_eq!(got, rarest, "the branch scores `e` alone");
    assert_ne!(got, both, "`c` adds to the scores of unpruned BM25");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn the_cutoff_leaves_out_no_word_when_the_reads_come_to_exactly_m() {
    // `c` and `e` are each in 6,000 of 12,500 texts, always together, so
    // both are in more than X of them. Reading both words' token rows is
    // 12,000 rows, M, and not more, so no word is left out, and the branch
    // gives unpruned BM25's results for both. Max-score cannot stop after
    // the first word: `e`'s bound, 2.2 times its idf of about 0.73, is above
    // every text's whole score, about 1.21.
    let w = World::new().await;
    let names: Vec<String> = (0..12_500)
        .map(|i| {
            if i < 6_000 {
                format!("c e b{i}")
            } else {
                format!("b{i}")
            }
        })
        .collect();
    support::texts::load(&w.db, w.tenant, SCOPE, &names, &vec![None; names.len()]).await;
    support::bm25::install(&w.db.admin().await).await;
    let mut client = w.db.login().await;
    let tx = seeing_raw(&w, &mut client, &[SCOPE]).await;
    let ranked = async |function, query| {
        support::bm25::ranked(&tx, function, w.tenant, query, at(2024, 6, 1), None, 10).await
    };
    let got = ranked(support::bm25::BRANCH, "c e").await;
    let both = ranked(support::bm25::UNPRUNED, "c e").await;
    let one = ranked(support::bm25::UNPRUNED, "c").await;
    assert_eq!(got.len(), 10);
    assert_eq!(got, both, "the branch scores both words");
    assert_ne!(got, one, "`e` adds to the scores of unpruned BM25");
    tx.rollback().await.unwrap();
}

/// Loads `names` into the default Scope, and returns what the branch and
/// unpruned BM25 give for `query` at a limit of 10.
async fn branch_and_unpruned(names: &[String], query: &str) -> (Vec<Ranked>, Vec<Ranked>) {
    let w = World::new().await;
    support::texts::load(&w.db, w.tenant, SCOPE, names, &vec![None; names.len()]).await;
    support::bm25::install(&w.db.admin().await).await;
    let mut client = w.db.login().await;
    let tx = seeing_raw(&w, &mut client, &[SCOPE]).await;
    let mut got = Vec::new();
    for function in [support::bm25::BRANCH, support::bm25::UNPRUNED] {
        got.push(
            support::bm25::ranked(&tx, function, w.tenant, query, at(2024, 6, 1), None, 10).await,
        );
    }
    tx.rollback().await.unwrap();
    let unpruned = got.pop().unwrap();
    (got.pop().unwrap(), unpruned)
}

#[tokio::test]
async fn max_score_counts_only_the_texts_that_can_reach_the_threshold_against_m() {
    // `w` is in 7,000 of 7,500 texts and `c` in all. The 100 texts that say
    // `w` twice are the best. After scoring `w`, 7,040 rows are read, and of
    // the other texts only those 60 can still reach the threshold, so the
    // lookups of `c` for them stay within M, 12,000, and nothing is cut. The
    // 6,900 texts that say `w` once cannot reach it, and counting their
    // lookups would pass M and leave `c` out.
    let names: Vec<String> = (0..7_500)
        .map(|i| match i {
            0..100 => "w w c".to_string(),
            100..7_000 => format!("w c b{i} q{i}"),
            _ => format!("c z{i}"),
        })
        .collect();
    let (got, unpruned) = branch_and_unpruned(&names, "w c").await;
    assert_eq!(got.len(), 10);
    assert_eq!(got, unpruned);
}

#[tokio::test]
async fn max_score_drops_a_text_that_can_no_longer_reach_the_threshold_before_the_next_word() {
    // Ten texts say `p` and `q` three times each and are the best. The other
    // 4,090 that say `p` could reach the threshold until `q` is scored, and
    // none says `q`, so all are dropped then, and the lookups of `r` for
    // them are never counted. Counting them would pass M, 12,000, and leave
    // every word but `p` out.
    let names: Vec<String> = (0..12_500)
        .map(|i| match i {
            0..10 => "p p p q q q r".to_string(),
            10..4_100 => format!("p r x{i}"),
            4_100..9_090 => format!("q r y{i}"),
            _ => format!("r z{i}"),
        })
        .collect();
    let (got, unpruned) = branch_and_unpruned(&names, "p q r").await;
    assert_eq!(got.len(), 10);
    assert_eq!(got, unpruned);
}

#[tokio::test]
async fn max_score_reads_up_to_exactly_m_rows_without_a_cut() {
    // As above, but 5,000 texts say `w` twice. Scoring `w` reads 7,000 rows,
    // the best 40 add 40 lookups of `c`, and the other 4,960 that say `w`
    // twice can still reach the threshold: 12,000 rows in all, M, and not
    // more, so nothing is cut.
    let names: Vec<String> = (0..7_500)
        .map(|i| match i {
            0..5_000 => "w w c".to_string(),
            5_000..7_000 => format!("w c b{i} q{i}"),
            _ => format!("c z{i}"),
        })
        .collect();
    let (got, unpruned) = branch_and_unpruned(&names, "w c").await;
    assert_eq!(got.len(), 10);
    assert_eq!(got, unpruned);
}

#[tokio::test]
async fn the_cutoff_keeps_a_word_in_exactly_x_of_the_texts() {
    // Of 61,000 texts, `j` is in 6,050 and `k` in exactly 6,100, X of them,
    // so the cutoff keeps both. Reading both words' token rows is 12,150,
    // more than M, so the cutoff applies, and both words are scored whole.
    let names: Vec<String> = (0..61_000)
        .map(|i| match i {
            0..6_050 => format!("j k b{i}"),
            6_050..6_100 => format!("k b{i}"),
            _ => format!("b{i}"),
        })
        .collect();
    let (got, unpruned) = branch_and_unpruned(&names, "j k").await;
    assert_eq!(got.len(), 10);
    assert_eq!(got, unpruned);
}

#[tokio::test]
async fn the_cutoff_ignores_a_word_whose_only_text_the_callers_transaction_replaced() {
    // As above, both words are in more than X of the texts and the cutoff
    // keeps the rarer, `e`. The query also says `zulu`, whose only text, a
    // Sentence, the caller's own transaction has replaced. Its count with
    // that change is zero, so it is no word of the query and changes nothing.
    let w = World::new().await;
    load_cutoff_texts(&w).await;
    let zulu = edge_saying(&w, SCOPE, "zulu").await;
    let mut client = w.db.login().await;
    let tx = seeing_raw(&w, &mut client, &[SCOPE, "billing"]).await;
    replace_sentence(&tx, &w, zulu, "yankee").await;
    let ranked = async |function, query| {
        support::bm25::ranked(&tx, function, w.tenant, query, at(2024, 6, 1), None, 10).await
    };
    let got = ranked(support::bm25::BRANCH, "c e zulu").await;
    let rarest = ranked(support::bm25::UNPRUNED, "e").await;
    assert_eq!(got.len(), 10);
    assert_eq!(got, rarest, "the branch scores `e` alone");
    tx.rollback().await.unwrap();
}
