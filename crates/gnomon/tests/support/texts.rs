//! Searchable texts in bulk, for the plan tests of full-text Search and
//! Resolution (#122), and the reads a plan makes of a table.
//!
//! The plan tests need enough token rows that the planner has a reason to
//! read a word's rows by key, and texts whose words they choose, so they know
//! how many token rows each query word has.

use std::ops::Sub;

use tokio_postgres::types::Type;
use uuid::Uuid;

use super::TestDb;

/// A loaded Node and its one Version.
#[derive(Debug, Clone, Copy)]
pub struct Loaded {
    pub node: Uuid,
    pub version: Uuid,
}

/// Loads one `company` Node per name in `scope`, each with one Version that
/// is valid at every instant and current since 2024-01-01 and whose only
/// property is that name, and one current Summary of each Node with the text
/// `summaries` gives, where it gives one. The rows are inserted as the
/// superuser with `session_replication_role = replica`, which is quicker
/// than writing them through the Store, so no trigger writes their search
/// texts, token rows or name rows. They are then written by the function the
/// search index trigger calls, with the Scope's worker's claims, as
/// `support::perf::index_search_text` writes them, so the BM25 counts take
/// them in too. Every table is analyzed after.
pub async fn load(
    db: &TestDb,
    tenant: gnomon::TenantId,
    scope: &str,
    names: &[String],
    summaries: &[Option<String>],
) -> Vec<Loaded> {
    assert_eq!(names.len(), summaries.len());
    let loaded: Vec<Loaded> = names
        .iter()
        .map(|_| Loaded {
            node: Uuid::new_v4(),
            version: Uuid::new_v4(),
        })
        .collect();
    let nodes: Vec<Uuid> = loaded.iter().map(|l| l.node).collect();
    let versions: Vec<Uuid> = loaded.iter().map(|l| l.version).collect();
    let props: Vec<String> = names
        .iter()
        .map(|n| serde_json::json!({ "name": n }).to_string())
        .collect();
    let (summary_nodes, summary_texts): (Vec<Uuid>, Vec<String>) = loaded
        .iter()
        .zip(summaries)
        .filter_map(|(l, s)| s.clone().map(|s| (l.node, s)))
        .unzip();
    let summary_ids: Vec<Uuid> = summary_nodes.iter().map(|_| Uuid::new_v4()).collect();

    let mut admin = db.admin().await;
    let tx = admin.transaction().await.unwrap();
    tx.batch_execute("set local session_replication_role = replica")
        .await
        .unwrap();
    tx.execute_typed(
        "insert into gnomon.node (tenant_id, scope, id, kind)
         select $1, $2, x, 'company' from unnest($3::uuid[]) x",
        &[
            (&tenant.0, Type::UUID),
            (&scope, Type::TEXT),
            (&nodes, Type::UUID_ARRAY),
        ],
    )
    .await
    .unwrap();
    tx.execute_typed(
        "insert into gnomon.version (tenant_id, scope, id, node_id, props,
                                     valid_from, valid_from_precision, valid_to, valid_to_precision,
                                     recorded_from, merge_rule)
         select $1, $2, x.id, x.node, x.props::jsonb, '-infinity', 'unknown', 'infinity',
                'unknown', '2024-01-01', 'recency'
         from unnest($3::uuid[], $4::uuid[], $5::text[]) x(id, node, props)",
        &[
            (&tenant.0, Type::UUID),
            (&scope, Type::TEXT),
            (&versions, Type::UUID_ARRAY),
            (&nodes, Type::UUID_ARRAY),
            (&props, Type::TEXT_ARRAY),
        ],
    )
    .await
    .unwrap();
    tx.execute_typed(
        "insert into gnomon.summary (tenant_id, scope, id, node_id, content, as_of_valid,
                                     recorded_from)
         select $1, $2, x.id, x.node, x.content, '2024-01-01', '2024-01-01'
         from unnest($3::uuid[], $4::uuid[], $5::text[]) x(id, node, content)",
        &[
            (&tenant.0, Type::UUID),
            (&scope, Type::TEXT),
            (&summary_ids, Type::UUID_ARRAY),
            (&summary_nodes, Type::UUID_ARRAY),
            (&summary_texts, Type::TEXT_ARRAY),
        ],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    super::vectors::index(&mut admin, tenant, scope, "version", &versions).await;
    super::vectors::index(&mut admin, tenant, scope, "summary", &summary_ids).await;
    admin.batch_execute("analyze").await.unwrap();
    loaded
}

/// What a backend has read of one table: its sequential scans, its index
/// scans, the rows those index scans fetched from the table, and the
/// entries they read from its indexes. An index-only scan fetches no row
/// whose page is all-visible, so only the entries show what it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reads {
    pub sequential_scans: i64,
    pub index_scans: i64,
    pub rows_fetched: i64,
    pub index_entries: i64,
}

impl Sub for Reads {
    type Output = Reads;
    fn sub(self, before: Reads) -> Reads {
        Reads {
            sequential_scans: self.sequential_scans - before.sequential_scans,
            index_scans: self.index_scans - before.index_scans,
            rows_fetched: self.rows_fetched - before.rows_fetched,
            index_entries: self.index_entries - before.index_entries,
        }
    }
}

/// The reads of `table` in this backend's pending statistics. The views also
/// count the backend's earlier transactions until their statistics are
/// flushed, so a test reads them before and after a call and takes the
/// difference, as `full_vector_reads` in `vector_search.rs` does.
pub async fn reads(tx: &tokio_postgres::Transaction<'_>, table: &str) -> Reads {
    let r = tx
        .query_typed(
            "select coalesce(t.seq_scan, 0), coalesce(t.idx_scan, 0),
                    coalesce(t.idx_tup_fetch, 0),
                    (select coalesce(sum(pg_stat_get_xact_tuples_returned(i.indexrelid)), 0)
                     from pg_index i where i.indrelid = t.relid)::bigint
             from pg_stat_xact_user_tables t where t.relid = $1::regclass",
            &[(&table, Type::TEXT)],
        )
        .await
        .unwrap();
    Reads {
        sequential_scans: r[0].get(0),
        index_scans: r[0].get(1),
        rows_fetched: r[0].get(2),
        index_entries: r[0].get(3),
    }
}

/// Vacuums and analyzes `table` until every page of it is all-visible, so
/// no dead row version and no index entry of one is left for a plan test to
/// read, and an index-only scan fetches no row.
///
/// One `vacuum analyze` does not promise that. A backend of the test's
/// database that holds a snapshot, such as an autovacuum worker analyzing
/// another of the tables the test just loaded, keeps the row versions that
/// died after it took the snapshot: they stay with their index entries, and
/// their pages are not all-visible. And when only a few pages hold dead row
/// versions, as when autovacuum has already cleaned the table while the test
/// was still updating it, VACUUM skips the indexes and leaves the entries of
/// those versions to be read once by the next scan. So this asks for the
/// index pass every time and tries again until `pg_class` counts as many
/// all-visible pages as pages, which needs both done.
pub async fn vacuum_until_clean(db: &TestDb, table: &str) {
    let admin = db.admin().await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        admin
            .batch_execute(&format!("vacuum (index_cleanup on, analyze) {table}"))
            .await
            .unwrap();
        let r = admin
            .query_typed(
                "select relpages, relallvisible from pg_class where oid = $1::regclass",
                &[(&table, Type::TEXT)],
            )
            .await
            .unwrap();
        let (pages, visible): (i32, i32) = (r[0].get(0), r[0].get(1));
        if visible == pages {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{table} still has {} of {pages} pages not all-visible after vacuuming for 60s",
            pages - visible
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// The settings a plan test runs its call under: the defaults, and nested
/// loops off, which stands in for the planner's misestimates under RLS
/// (ADR-0010) by pushing it off the plan a lookup by key needs.
pub const PLAN_SETTINGS: [&str; 2] = ["", "set local enable_nestloop = off"];

/// Loads `n` Edges of the root Kind in `scope`, each from one Node [`load`]
/// writes to the next, with one Version as `load` gives its Nodes and a
/// Sentence `edge <i>`, as the superuser with triggers off, as `load` does.
/// A plan test loads them so that a lookup of `sentence` that is no probe of
/// its key reads every row: with fewer than a few hundred rows and no
/// statistics, the planner scans the primary key's index for a condition on
/// its later columns, which reads only the matching rows.
pub async fn load_edges_with_sentences(
    db: &TestDb,
    tenant: gnomon::TenantId,
    scope: &str,
    n: usize,
) {
    let names: Vec<String> = (0..=n).map(|i| format!("endpoint {i}")).collect();
    let nodes: Vec<Uuid> = load(db, tenant, scope, &names, &vec![None; names.len()])
        .await
        .into_iter()
        .map(|l| l.node)
        .collect();
    let edges: Vec<Uuid> = (0..n).map(|_| Uuid::new_v4()).collect();
    let versions: Vec<Uuid> = (0..n).map(|_| Uuid::new_v4()).collect();
    let sentences: Vec<String> = (0..n).map(|i| format!("edge {i}")).collect();
    let mut admin = db.admin().await;
    let tx = admin.transaction().await.unwrap();
    tx.batch_execute("set local session_replication_role = replica")
        .await
        .unwrap();
    tx.execute_typed(
        "insert into gnomon.edge (tenant_id, scope, id, kind, source_id, target_id)
         select $1, $2, x.id, 'edge', x.source, x.target
         from unnest($3::uuid[], $4::uuid[], $5::uuid[]) x(id, source, target)",
        &[
            (&tenant.0, Type::UUID),
            (&scope, Type::TEXT),
            (&edges, Type::UUID_ARRAY),
            (&nodes[..n].to_vec(), Type::UUID_ARRAY),
            (&nodes[1..].to_vec(), Type::UUID_ARRAY),
        ],
    )
    .await
    .unwrap();
    tx.execute_typed(
        "insert into gnomon.version (tenant_id, scope, id, edge_id, props,
                                     valid_from, valid_from_precision, valid_to, valid_to_precision,
                                     recorded_from, merge_rule)
         select $1, $2, x.id, x.edge, '{}', '-infinity', 'unknown', 'infinity', 'unknown',
                '2024-01-01', 'recency'
         from unnest($3::uuid[], $4::uuid[]) x(id, edge)",
        &[
            (&tenant.0, Type::UUID),
            (&scope, Type::TEXT),
            (&versions, Type::UUID_ARRAY),
            (&edges, Type::UUID_ARRAY),
        ],
    )
    .await
    .unwrap();
    tx.execute_typed(
        "insert into gnomon.sentence (tenant_id, scope, version_id, sentence)
         select $1, $2, x.id, x.sentence from unnest($3::uuid[], $4::text[]) x(id, sentence)",
        &[
            (&tenant.0, Type::UUID),
            (&scope, Type::TEXT),
            (&versions, Type::UUID_ARRAY),
            (&sentences, Type::TEXT_ARRAY),
        ],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

/// Who a plan test runs its call as.
#[derive(Clone, Copy, Debug)]
pub enum RunAs {
    /// The worker of the World's Scope, under row-level security.
    Worker,
    /// The operator, the superuser, whose own writes run the search index
    /// trigger outside row-level security, as the texts fixture's load does:
    /// no policy repeats a Tenant term.
    Operator,
}

/// Runs `call`, a query that returns one count, as the worker of `w`, in a
/// transaction of its own under each of [`PLAN_SETTINGS`], and returns, for
/// each setting, the reads of `table` the call made and the count.
pub async fn reads_of_call(
    w: &super::erasure::World,
    table: &str,
    call: &str,
    params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)],
) -> Vec<(&'static str, Reads, i64)> {
    reads_of_call_as(w, RunAs::Worker, table, call, params).await
}

/// As [`reads_of_call`], run as `who`.
pub async fn reads_of_call_as(
    w: &super::erasure::World,
    who: RunAs,
    table: &str,
    call: &str,
    params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)],
) -> Vec<(&'static str, Reads, i64)> {
    let mut client = match who {
        RunAs::Worker => w.db.login().await,
        RunAs::Operator => w.db.admin().await,
    };
    let mut out = vec![];
    for setting in PLAN_SETTINGS {
        let tx = match who {
            RunAs::Worker => w.raw(&mut client).await,
            RunAs::Operator => client.transaction().await.unwrap(),
        };
        if !setting.is_empty() {
            tx.batch_execute(setting).await.unwrap();
        }
        let before = reads(&tx, table).await;
        let count: i64 = tx.query_typed(call, params).await.unwrap()[0].get(0);
        let after = reads(&tx, table).await;
        tx.rollback().await.unwrap();
        out.push((setting, after - before, count));
    }
    out
}

/// How many Nodes the plan tests load.
pub const PLAN_NODES: usize = 4_000;

/// Loads the plan tests' texts in `w`'s Scope: [`PLAN_NODES`] Nodes, Node
/// `i` named `alpha<i % 20> beta<i % 400> n<i>`, each with a Summary
/// `alpha<i % 20> gamma<i % 400> s<i>`. So `alpha3` is in 200 names and 200
/// Summaries, `beta7` in 10 names and `gamma7` in 10 Summaries, no text
/// holds `alpha3` with either, and every text that holds a word holds it once
/// in three words, so all of them score alike.
pub async fn load_plan_texts(w: &super::erasure::World) -> Vec<Loaded> {
    let names: Vec<String> = (0..PLAN_NODES)
        .map(|i| format!("alpha{} beta{} n{i}", i % 20, i % 400))
        .collect();
    let summaries: Vec<Option<String>> = (0..PLAN_NODES)
        .map(|i| Some(format!("alpha{} gamma{} s{i}", i % 20, i % 400)))
        .collect();
    load(&w.db, w.tenant, super::erasure::SCOPE, &names, &summaries).await
}

/// Stores one full vector for every search text of `w`'s Scope that has none,
/// in one transaction, and gives the texts, and the names with the same text,
/// their bits. The rows are written as the superuser with every trigger and
/// check of the tables running, and with the claims of the Scope's worker,
/// under which the commit checks them.
pub async fn embed_every_text(w: &super::erasure::World) {
    let mut admin = w.db.admin().await;
    let tx = admin.transaction().await.unwrap();
    tx.query_typed(
        "select set_config('request.jwt.claims', $1, true)",
        &[(&w.claims(), Type::TEXT)],
    )
    .await
    .unwrap();
    tx.batch_execute(
        "insert into gnomon.embedding (tenant_id, scope, text_hash, embedding)
         select distinct t.tenant_id, t.scope, t.text_hash,
                gnomon.embedding_vector(array_fill(1::real, array[gnomon.embedding_dimension()]))
         from gnomon.search_text t where t.q is null and t.text_hash is not null;
         update gnomon.search_text set q = null where q is null and text_hash is not null;
         update gnomon.node_name n set q = null
         where n.q is null
           and exists (select from gnomon.embedding e
                       where e.tenant_id = n.tenant_id and e.scope = n.scope
                         and e.text_hash = n.text_hash)",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}
