//! Kinds and their merge rules.

use serde_json::Value;

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::Transaction;
use crate::{Error, Kind, KindOf, MergeRule, NewKind, TenantId};

/// Kinds.
impl Transaction {
    /// As [`Caller::register_kind`](crate::Caller::register_kind), in this
    /// transaction. A Kind that names another Tenant than the transaction's
    /// fails with [`Error::TenantMismatch`].
    pub async fn register_kind(&mut self, kind: &NewKind) -> Result<Kind, Error> {
        let call = self.call();
        self.in_tenant(kind.tenant)?;
        let (source, target) = match &kind.of {
            KindOf::Node => (None, None),
            KindOf::Edge { source, target } => (Some(source), Some(target)),
        };
        let kind_of = kind.of.sql_name();
        self.query(
            "select gnomon.register_kind($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                (&self.tenant.0, Type::UUID),
                (&kind.name, Type::TEXT),
                (&kind_of, Type::TEXT),
                (&kind.parent, Type::TEXT),
                (&kind.properties, Type::JSONB),
                (&kind.search, Type::TEXT_ARRAY),
                (&source, Type::TEXT_ARRAY),
                (&target, Type::TEXT_ARRAY),
            ],
        )
        .await?;
        let registered = read_kind(self, &kind.name).await?;
        self.done(
            call,
            registered.expect("a Kind just registered is visible to its registrant"),
        )
    }

    /// As [`Caller::set_merge_rule`](crate::Caller::set_merge_rule), in this
    /// transaction.
    pub async fn set_merge_rule(&mut self, kind: &str, rule: MergeRule) -> Result<(), Error> {
        let call = self.call();
        self.query(
            "select gnomon.set_merge_rule($1, $2, $3)",
            &[
                (&self.tenant.0, Type::UUID),
                (&kind, Type::TEXT),
                (&rule.as_sql(), Type::TEXT),
            ],
        )
        .await?;
        self.done(call, ())
    }

    /// As [`Caller::merge_rule`](crate::Caller::merge_rule), in this
    /// transaction.
    pub async fn merge_rule(&mut self, kind: &str) -> Result<MergeRule, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select gnomon.kind_merge_rule($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&kind, Type::TEXT)],
            )
            .await?;
        let rule = MergeRule::try_from(rows[0].get::<_, &str>(0))?;
        self.done(call, rule)
    }

    /// As [`Caller::read_kind`](crate::Caller::read_kind), in this
    /// transaction.
    pub async fn read_kind(&mut self, name: &str) -> Result<Option<Kind>, Error> {
        let call = self.call();
        let kind = read_kind(self, name).await?;
        self.done(call, kind)
    }

    /// As [`Caller::list_kinds`](crate::Caller::list_kinds), in this
    /// transaction.
    pub async fn list_kinds(&mut self) -> Result<Vec<Kind>, Error> {
        let call = self.call();
        let tenant = self.tenant;
        let rows = self
            .query(
                "select r.name, r.kind_of, r.parent, r.ancestors, r.properties, r.rules,
                        r.search, r.source_kinds, r.target_kinds, r.is_symmetric
                 from gnomon.kind k
                 cross join lateral gnomon.read_kind(k.tenant_id, k.name) r
                 where k.tenant_id = $1
                 order by r.name",
                &[(&tenant.0, Type::UUID)],
            )
            .await?;
        let kinds = rows.iter().map(|r| kind_record(tenant, r)).collect();
        self.done(call, kinds)
    }
}

/// The columns of `gnomon.read_kind`, in the order [`kind_record`] reads them.
const KIND_COLUMNS: &str = "name, kind_of, parent, ancestors, properties, rules, search,
                    source_kinds, target_kinds, is_symmetric";

async fn read_kind(tx: &Transaction, name: &str) -> Result<Option<Kind>, Error> {
    let tenant = tx.tenant;
    let rows = tx
        .query(
            &format!("select {KIND_COLUMNS} from gnomon.read_kind($1, $2)"),
            &[(&tenant.0, Type::UUID), (&name, Type::TEXT)],
        )
        .await?;
    Ok(rows.first().map(|r| kind_record(tenant, r)))
}

/// A Kind from a row of `gnomon.read_kind`'s columns, in their order.
fn kind_record(tenant: TenantId, r: &Row) -> Kind {
    let of = match r.get::<_, &str>(1) {
        "node" => KindOf::Node,
        "edge" => KindOf::Edge {
            source: r.get(7),
            target: r.get(8),
        },
        other => panic!("gnomon.read_kind returned kind_of {other:?}"),
    };
    let rules = match r.get::<_, Value>(5) {
        Value::Object(m) => m
            .into_iter()
            .map(|(property, rule)| match rule {
                Value::String(rule) => (property, rule),
                other => panic!("gnomon.read_kind returned rule {other} for {property}"),
            })
            .collect(),
        other => panic!("gnomon.read_kind returned rules {other}"),
    };
    Kind {
        tenant,
        name: r.get(0),
        of,
        parent: r.get(2),
        ancestors: r.get(3),
        properties: r.get(4),
        rules,
        search: r.get(6),
        symmetric: r.get(9),
    }
}
