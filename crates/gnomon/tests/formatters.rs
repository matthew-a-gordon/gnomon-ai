//! Formatters (#42): the text of a Context in each built-in format, from a
//! small graph. These tests need no database.

use gnomon::pipeline::{
    BoundPrecision, BoundRow, CitationRow, ContextRow, EdgeRow, Format, Formatter, NodeRow,
    SummaryRow,
};
use serde_json::{Map, json};

fn bound(at: Option<&str>, precision: BoundPrecision) -> BoundRow {
    BoundRow {
        at: at.map(str::to_owned),
        precision,
    }
}

fn props(v: serde_json::Value) -> Map<String, serde_json::Value> {
    v.as_object().unwrap().clone()
}

fn cite(episode: &str, property: &str) -> Option<Vec<CitationRow>> {
    Some(vec![CitationRow {
        episode: episode.to_owned(),
        property: Some(property.to_owned()),
        place: None,
    }])
}

/// A small graph:
/// - Acme's city, as Corrected: the Version says Cork, not Cobh.
/// - Jo works at Acme from "March 2024", asked at 2024-03-15, so the result is
///   uncertain.
/// - Jo's lease on a flat ended on 2024-06-30: an End of validity.
fn graph() -> Vec<ContextRow> {
    vec![
        ContextRow::Edge(EdgeRow {
            edge: "e1".into(),
            kind: "works_at".into(),
            source: "n1".into(),
            source_name: Some("Jo".into()),
            target: "n2".into(),
            target_name: Some("Acme, Inc.".into()),
            sentence: Some("Jo works at Acme.".into()),
            properties: props(json!({ "employment": "contract" })),
            valid_from: bound(Some("2024-03-01T00:00:00Z"), BoundPrecision::Month),
            valid_to: bound(None, BoundPrecision::Unknown),
            uncertain: true,
            citations: cite("ep1", "employment"),
        }),
        ContextRow::Node(NodeRow {
            node: "n2".into(),
            kind: "company".into(),
            name: Some("Acme, Inc.".into()),
            properties: props(json!({ "name": "Acme, Inc.", "hq_city": "Cork" })),
            valid_from: bound(None, BoundPrecision::Unknown),
            valid_to: bound(None, BoundPrecision::Unknown),
            uncertain: false,
            same_as: vec![],
            citations: cite("ep3", "hq_city"),
        }),
        ContextRow::Edge(EdgeRow {
            edge: "e2".into(),
            kind: "leases".into(),
            source: "n1".into(),
            source_name: Some("Jo".into()),
            target: "n3".into(),
            target_name: Some("Flat 4".into()),
            sentence: Some("Jo leased Flat 4.".into()),
            properties: props(json!({})),
            valid_from: bound(Some("2023-01-01T00:00:00Z"), BoundPrecision::Year),
            valid_to: bound(Some("2024-06-30T00:00:00Z"), BoundPrecision::Day),
            uncertain: false,
            citations: cite("ep2", "holds"),
        }),
        ContextRow::Edge(EdgeRow {
            edge: "e3".into(),
            kind: "works_at".into(),
            source: "n4".into(),
            source_name: Some("Al".into()),
            target: "n2".into(),
            target_name: Some("Acme, Inc.".into()),
            sentence: None,
            properties: props(json!({ "employment": "staff", "hours": 37.5 })),
            valid_from: bound(Some("2020-05-04T09:00:00Z"), BoundPrecision::Instant),
            valid_to: bound(None, BoundPrecision::Unknown),
            uncertain: false,
            citations: cite("ep4", "employment"),
        }),
        ContextRow::Summary(SummaryRow {
            node: "n1".into(),
            node_name: Some("Jo".into()),
            content: "Jo | a contractor.\nLikes tea.".into(),
            citations: cite("ep1", "employment"),
        }),
    ]
}

fn text(format: Format) -> String {
    format.formatter().format(&graph())
}

#[test]
fn toon_is_one_flat_table_per_kind_with_valid_time_precision_uncertain_and_citations() {
    let expected = r#"works_at[2]{edge,source,source_name,target,target_name,sentence,employment,hours,valid_from,valid_from_precision,valid_to,valid_to_precision,uncertain,citations}:
  e1,n1,Jo,n2,"Acme, Inc.",Jo works at Acme.,contract,null,"2024-03-01T00:00:00Z",month,null,unknown,true,ep1/employment
  e3,n4,Al,n2,"Acme, Inc.",null,staff,37.5,"2020-05-04T09:00:00Z",instant,null,unknown,false,ep4/employment
company[1]{node,hq_city,name,valid_from,valid_from_precision,valid_to,valid_to_precision,uncertain,citations}:
  n2,Cork,"Acme, Inc.",null,unknown,null,unknown,false,ep3/hq_city
leases[1]{edge,source,source_name,target,target_name,sentence,valid_from,valid_from_precision,valid_to,valid_to_precision,uncertain,citations}:
  e2,n1,Jo,n3,Flat 4,Jo leased Flat 4.,"2023-01-01T00:00:00Z",year,"2024-06-30T00:00:00Z",day,false,ep2/holds
summary[1]{node,node_name,content,citations}:
  n1,Jo,"Jo | a contractor.\nLikes tea.",ep1/employment"#;
    assert_eq!(text(Format::Toon), expected);
}

#[test]
fn markdown_is_one_table_per_kind_with_the_same_columns_as_toon() {
    let expected = "\
### works_at

| edge | source | source_name | target | target_name | sentence | employment | hours | valid_from | valid_from_precision | valid_to | valid_to_precision | uncertain | citations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| e1 | n1 | Jo | n2 | Acme, Inc. | Jo works at Acme. | contract |  | 2024-03-01T00:00:00Z | month |  | unknown | true | ep1/employment |
| e3 | n4 | Al | n2 | Acme, Inc. |  | staff | 37.5 | 2020-05-04T09:00:00Z | instant |  | unknown | false | ep4/employment |

### company

| node | hq_city | name | valid_from | valid_from_precision | valid_to | valid_to_precision | uncertain | citations |
|---|---|---|---|---|---|---|---|---|
| n2 | Cork | Acme, Inc. |  | unknown |  | unknown | false | ep3/hq_city |

### leases

| edge | source | source_name | target | target_name | sentence | valid_from | valid_from_precision | valid_to | valid_to_precision | uncertain | citations |
|---|---|---|---|---|---|---|---|---|---|---|---|
| e2 | n1 | Jo | n3 | Flat 4 | Jo leased Flat 4. | 2023-01-01T00:00:00Z | year | 2024-06-30T00:00:00Z | day | false | ep2/holds |

### summary

| node | node_name | content | citations |
|---|---|---|---|
| n1 | Jo | Jo \\| a contractor. Likes tea. | ep1/employment |";
    assert_eq!(text(Format::Markdown), expected);
}

#[test]
fn json_compact_nests_each_bound_with_its_precision() {
    let compact = text(Format::JsonCompact);
    assert!(!compact.contains('\n'));
    let rows: serde_json::Value = serde_json::from_str(&compact).unwrap();
    assert_eq!(rows[0]["valid_from"]["precision"], "month");
    assert_eq!(rows[0]["uncertain"], true);
    assert_eq!(rows[0]["citations"][0]["episode"], "ep1");
    assert_eq!(rows[2]["valid_to"]["at"], "2024-06-30T00:00:00Z");
    assert_eq!(rows[2]["valid_to"]["precision"], "day");
    assert_eq!(rows.as_array().unwrap().len(), 5);
}

#[test]
fn json_pretty_holds_the_same_value_as_compact_with_line_breaks() {
    let pretty = text(Format::JsonPretty);
    assert!(pretty.starts_with("[\n  {\n    \"type\": \"edge\","));
    let a: serde_json::Value = serde_json::from_str(&pretty).unwrap();
    let b: serde_json::Value = serde_json::from_str(&text(Format::JsonCompact)).unwrap();
    assert_eq!(a, b);
}

#[test]
fn no_rows_make_the_empty_text_of_each_format() {
    assert_eq!(Format::JsonCompact.formatter().format(&[]), "[]");
    assert_eq!(Format::JsonPretty.formatter().format(&[]), "[]");
    assert_eq!(Format::Toon.formatter().format(&[]), "");
    assert_eq!(Format::Markdown.formatter().format(&[]), "");
}

#[test]
fn a_format_is_named_by_a_string_that_round_trips() {
    for f in Format::ALL {
        assert_eq!(f.name().parse::<Format>().unwrap(), f);
    }
    assert!("yaml".parse::<Format>().is_err());
}

#[test]
fn toon_quotes_strings_a_decoder_would_misread() {
    let row = |name: &str| {
        ContextRow::Node(NodeRow {
            node: "n".into(),
            kind: "thing".into(),
            name: None,
            properties: props(json!({ "v": name })),
            valid_from: bound(None, BoundPrecision::Unknown),
            valid_to: bound(None, BoundPrecision::Unknown),
            uncertain: false,
            same_as: vec![],
            citations: None,
        })
    };
    let cell = |s: &str| {
        let out = Format::Toon.formatter().format(&[row(s)]);
        out.lines()
            .nth(1)
            .unwrap()
            .split(',')
            .nth(1)
            .unwrap()
            .to_owned()
    };
    assert_eq!(cell("plain words"), "plain words");
    assert_eq!(cell("true"), "\"true\"");
    assert_eq!(cell("42"), "\"42\"");
    assert_eq!(cell("-x"), "\"-x\"");
    assert_eq!(cell(""), "\"\"");
    assert_eq!(cell(" padded"), "\" padded\"");
    assert_eq!(cell("say \"hi\""), "\"say \\\"hi\\\"\"");
}

#[test]
fn a_property_named_like_a_fixed_column_gets_a_prefix() {
    let row = ContextRow::Node(NodeRow {
        node: "n1".into(),
        kind: "thing".into(),
        name: None,
        properties: props(json!({ "node": "x" })),
        valid_from: bound(None, BoundPrecision::Unknown),
        valid_to: bound(None, BoundPrecision::Unknown),
        uncertain: false,
        same_as: vec!["Other".into()],
        citations: None,
    });
    let out = Format::Toon.formatter().format(&[row]);
    assert_eq!(
        out,
        "thing[1]{node,property.node,valid_from,valid_from_precision,valid_to,valid_to_precision,uncertain,same_as}:\n  n1,x,null,unknown,null,unknown,false,Other"
    );
}
