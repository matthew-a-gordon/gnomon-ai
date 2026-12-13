//! Kinds and their merge rules.

use serde_json::Value;

use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{ColumnSource, Columns, json_type, only_row};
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
                &format!("select gnomon.kind_merge_rule($1, $2) as {}", MERGE_RULE[0]),
                &[(&self.tenant.0, Type::UUID), (&kind, Type::TEXT)],
            )
            .await?;
        let row = only_row(&rows, "gnomon.kind_merge_rule")?;
        let rule = merge_rule(&Columns::new(row, 0, &MERGE_RULE, "gnomon.kind_merge_rule"))?;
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
        let columns = KIND_COLUMNS.map(|column| format!("r.{column}")).join(", ");
        let rows = self
            .query(
                &format!(
                    "select {columns}
                     from gnomon.kind k
                     cross join lateral gnomon.read_kind(k.tenant_id, k.name) r
                     where k.tenant_id = $1
                     order by r.name"
                ),
                &[(&tenant.0, Type::UUID)],
            )
            .await?;
        let kinds = rows
            .iter()
            .map(|r| {
                let columns = Columns::new(r, 0, &KIND_COLUMNS, "gnomon.read_kind");
                kind_record(tenant, &columns)
            })
            .collect::<Result<_, _>>()?;
        self.done(call, kinds)
    }
}

/// The column of `gnomon.kind_merge_rule`, which returns one value.
const MERGE_RULE: [&str; 1] = ["merge_rule"];

/// The columns of `gnomon.read_kind`, in the order [`kind_record`] reads them.
const KIND_COLUMNS: [&str; 10] = [
    "name",
    "kind_of",
    "parent",
    "ancestors",
    "properties",
    "rules",
    "search",
    "source_kinds",
    "target_kinds",
    "is_symmetric",
];

async fn read_kind(tx: &Transaction, name: &str) -> Result<Option<Kind>, Error> {
    let tenant = tx.tenant;
    let rows = tx
        .query(
            &format!(
                "select {} from gnomon.read_kind($1, $2)",
                KIND_COLUMNS.join(", ")
            ),
            &[(&tenant.0, Type::UUID), (&name, Type::TEXT)],
        )
        .await?;
    rows.first()
        .map(|r| {
            let columns = Columns::new(r, 0, &KIND_COLUMNS, "gnomon.read_kind");
            kind_record(tenant, &columns)
        })
        .transpose()
}

/// A merge rule from `columns`, a shape of [`MERGE_RULE`].
fn merge_rule<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<MergeRule, Error> {
    columns.parse(0)
}

/// A Kind of `tenant` from `columns`, a shape of [`KIND_COLUMNS`].
fn kind_record<R: ColumnSource>(tenant: TenantId, columns: &Columns<'_, R>) -> Result<Kind, Error> {
    let of = match columns.get::<&str>(1)? {
        "node" => KindOf::Node,
        "edge" => KindOf::Edge {
            source: columns.get(7)?,
            target: columns.get(8)?,
        },
        other => {
            return Err(columns.unexpected(1, format!("no kind of Kind is named {other:?}")));
        }
    };
    let rules = columns
        .object(5)?
        .into_iter()
        .map(|(property, rule)| match rule {
            Value::String(rule) => Ok((property, rule)),
            other => Err(columns.unexpected(
                5,
                format!("{}, where the name of a rule belongs", json_type(&other)),
            )),
        })
        .collect::<Result<_, Error>>()?;
    Ok(Kind {
        tenant,
        name: columns.get(0)?,
        of,
        parent: columns.get(2)?,
        ancestors: columns.get(3)?,
        properties: columns.get(4)?,
        rules,
        search: columns.get(6)?,
        symmetric: columns.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio_postgres::types::Type;

    use super::*;
    use crate::transaction::columns::{FakeRow, assert_refuses, unexpected};

    fn tenant() -> TenantId {
        TenantId(uuid::Uuid::from_u128(1))
    }

    /// A row of `gnomon.read_kind`, of an Edge Kind with a ranked property.
    fn row() -> FakeRow {
        FakeRow::default()
            .with(&"works_at", Type::TEXT)
            .with(&"edge", Type::TEXT)
            .with(&Some("edge"), Type::TEXT)
            .with(&vec!["edge"], Type::TEXT_ARRAY)
            .with(&json!({ "type": "object" }), Type::JSONB)
            .with(&json!({ "role": "ranked" }), Type::JSONB)
            .with(&vec!["sentence"], Type::TEXT_ARRAY)
            .with(&Some(vec!["person"]), Type::TEXT_ARRAY)
            .with(&Some(vec!["company"]), Type::TEXT_ARRAY)
            .with(&false, Type::BOOL)
    }

    fn decode(row: &FakeRow) -> Result<Kind, Error> {
        kind_record(
            tenant(),
            &Columns::new(row, 0, &KIND_COLUMNS, "gnomon.read_kind"),
        )
    }

    #[test]
    fn a_well_formed_row_decodes_to_its_kind() {
        let edge = Kind {
            tenant: tenant(),
            name: "works_at".into(),
            of: KindOf::Edge {
                source: vec!["person".into()],
                target: vec!["company".into()],
            },
            parent: Some("edge".into()),
            ancestors: vec!["edge".into()],
            properties: json!({ "type": "object" }),
            rules: [("role".to_owned(), "ranked".to_owned())].into(),
            search: vec!["sentence".into()],
            symmetric: false,
        };
        assert_eq!(decode(&row()).unwrap(), edge);

        // A Node Kind has no source or target lists, which are null.
        let node = row().replaced(1, &"node", Type::TEXT).nulled(7).nulled(8);
        assert_eq!(decode(&node).unwrap().of, KindOf::Node);
    }

    #[test]
    fn a_kind_row_that_does_not_match_is_refused() {
        assert_refuses(&row(), "gnomon.read_kind", &KIND_COLUMNS, &[2], &[], decode);
    }

    #[test]
    fn an_unknown_kind_of_names_the_column_and_the_value() {
        assert_eq!(
            unexpected(decode(&row().replaced(1, &"hyperedge", Type::TEXT))),
            "gnomon.read_kind, column kind_of: no kind of Kind is named \"hyperedge\""
        );
    }

    #[test]
    fn rules_that_are_not_an_object_of_names_are_refused_without_their_values() {
        for (rules, why) in [
            (
                json!(["ranked"]),
                "a JSON array, where a JSON object belongs",
            ),
            (
                json!({ "role": 7 }),
                "a JSON number, where the name of a rule belongs",
            ),
        ] {
            assert_eq!(
                unexpected(decode(&row().replaced(5, &rules, Type::JSONB))),
                format!("gnomon.read_kind, column rules: {why}")
            );
        }
    }

    #[test]
    fn a_merge_rule_decodes_and_refuses_a_row_that_does_not_match() {
        let row = FakeRow::default().with(&"ranked", Type::TEXT);
        let decode = |row: &FakeRow| {
            merge_rule(&Columns::new(row, 0, &MERGE_RULE, "gnomon.kind_merge_rule"))
        };

        assert_eq!(decode(&row).unwrap(), MergeRule::Ranked);
        assert_refuses(
            &row,
            "gnomon.kind_merge_rule",
            &MERGE_RULE,
            &[],
            &[],
            decode,
        );
        assert_eq!(
            unexpected(decode(&row.replaced(0, &"loudest", Type::TEXT))),
            "gnomon.kind_merge_rule, column merge_rule: no merge rule is named \"loudest\""
        );
    }
}
