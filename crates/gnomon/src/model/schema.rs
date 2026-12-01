//! JSON Schema for structured output, in the profile of ADR-0002.
//!
//! The schema a vendor is sent can be looser than the one asked for, because
//! [`check`] checks every reply against the one asked for.

use std::cmp::Ordering;

use serde_json::{Map, Number, Value, json};

/// The bounds Anthropic's structured output refuses (ADR-0002). It takes a
/// `minItems` of 0 or 1, but all are checked on the reply, so all are left
/// out.
const BOUNDS: [&str; 8] = [
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
];

/// The most bytes of JSON that [`spread`] may add to a schema. A vendor takes
/// far less. Each copy it makes can hold an `anyOf` of its own, so with no
/// limit a small Kind could double at each of its levels.
const MOST_COPIED: usize = 256 * 1024;

/// The most violations a [`check`] names.
const MOST_VIOLATIONS: usize = 20;

/// The most characters of a violation a [`check`] gives. A violation can hold
/// a whole `enum`.
const LONGEST_VIOLATION: usize = 500;

/// `schema` as Anthropic's structured output takes it: [`spread`], with no
/// bounds and with every object closed.
pub(super) fn for_anthropic(schema: &Value) -> Value {
    let mut schema = spread(schema);
    change_each(&mut schema, &|schema| {
        schema.retain(|keyword, _| !BOUNDS.contains(&keyword.as_str()));
        close(schema);
    });
    schema
}

/// `schema` as OpenAI's strict mode takes it: [`spread`], with every object
/// closed and every property required, and each optional one a union with
/// null. [`from_openai`] turns a reply back.
pub(super) fn for_openai(schema: &Value) -> Value {
    let mut schema = spread(schema);
    change_each(&mut schema, &|schema| {
        close(schema);
        let Some(Value::Object(mut properties)) = schema.remove("properties") else {
            return;
        };
        for (name, property) in &mut properties {
            if !strings(schema.get("required")).any(|required| required == name) {
                *property = json!({"anyOf": [property.take(), {"type": "null"}]});
            }
        }
        let names: Vec<&String> = properties.keys().collect();
        schema.insert("required".to_owned(), json!(names));
        schema.insert("properties".to_owned(), properties.into());
    });
    schema
}

/// A reply to [`for_openai`]'s schema, as a reply to `schema` itself: without
/// each optional property that is null, which is how strict mode leaves one
/// out. To the Store a null would end the property.
///
/// Strict mode cannot tell a property left out from one given as null, so an
/// optional property whose own schema allows null is left out too. A reply
/// that is not JSON comes back as it is.
pub(super) fn from_openai(schema: &Value, reply: &str) -> String {
    let Ok(value) = serde_json::from_str(reply) else {
        return reply.to_owned();
    };
    // Closed, as OpenAI was sent it, so that an open object of an `anyOf`
    // does not take a reply written for another.
    let mut schema = spread(schema);
    change_each(&mut schema, &close);
    without_nulls(&schema, value).to_string()
}

fn without_nulls(schema: &Value, mut value: Value) -> Value {
    match &mut value {
        Value::Object(object) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            for (name, property) in properties.into_iter().flatten() {
                let is_required = strings(schema.get("required")).any(|r| r == name);
                if !is_required && object.get(name) == Some(&Value::Null) {
                    object.remove(name);
                } else if let Some(value) = object.get_mut(name) {
                    *value = without_nulls(property, value.take());
                }
            }
        }
        Value::Array(elements) => {
            if let Some(items) = schema.get("items") {
                for element in elements {
                    *element = without_nulls(items, element.take());
                }
            }
        }
        _ => {}
    }
    // The value was written for the schema it comes closest to, whose bounds
    // it may break.
    let schemas = schema.get("anyOf").and_then(Value::as_array);
    schemas
        .into_iter()
        .flatten()
        .map(|schema| (schema, without_nulls(schema, value.clone())))
        .min_by_key(|(schema, value)| {
            let mut broken = Broken::counted();
            find(schema, value, "", &mut broken);
            broken.count
        })
        .map_or(value, |(_, value)| value)
}

/// The schemas directly inside `schema`. The names of properties and the
/// values of `enum` and `const` are not schemas.
fn inside(schema: &mut Map<String, Value>) -> impl Iterator<Item = &mut Value> {
    schema
        .iter_mut()
        .flat_map(|(keyword, value)| -> Vec<&mut Value> {
            match (keyword.as_str(), value) {
                ("properties", Value::Object(properties)) => properties.values_mut().collect(),
                ("anyOf", Value::Array(schemas)) => schemas.iter_mut().collect(),
                ("items", items) => vec![items],
                _ => Vec::new(),
            }
        })
}

/// Makes `change` to `schema` and each schema inside it, the innermost first.
fn change_each(schema: &mut Value, change: &dyn Fn(&mut Map<String, Value>)) {
    if let Value::Object(schema) = schema {
        for schema in inside(schema) {
            change_each(schema, change);
        }
        change(schema);
    }
}

/// `schema` with each keyword beside an `anyOf`, except a description, moved
/// into each schema of that `anyOf`. Anthropic refuses `type` or `properties`
/// beside an `anyOf`. Once objects are closed, one that names some properties
/// beside the `anyOf` and others inside it could hold neither.
///
/// It copies at most [`MOST_COPIED`] bytes. An `anyOf` that would pass that
/// is left as it is, for the vendor to refuse.
fn spread(schema: &Value) -> Value {
    let mut schema = schema.clone();
    spread_within(&mut schema, &mut { MOST_COPIED });
    schema
}

fn spread_within(schema: &mut Value, left: &mut usize) {
    if let Value::Object(schema) = schema {
        spread_one(schema, left);
        for schema in inside(schema) {
            spread_within(schema, left);
        }
    }
}

/// [`spread`] for the `anyOf` of `schema` itself. `properties` and `required`
/// are merged. Where both sides have any other keyword, or both name a
/// property, the one inside the `anyOf` is kept.
fn spread_one(schema: &mut Map<String, Value>, left: &mut usize) {
    let Some(Value::Array(mut schemas)) = schema.remove("anyOf") else {
        return;
    };
    let description = schema.remove("description");
    let beside = Value::Object(std::mem::take(schema));
    // The size is taken before anything is copied.
    let copied = beside.to_string().len().saturating_mul(schemas.len());
    match (beside, left.checked_sub(copied)) {
        (Value::Object(beside), Some(rest)) => {
            *left = rest;
            for inside in schemas.iter_mut().filter_map(Value::as_object_mut) {
                merge(inside, &beside);
            }
        }
        (Value::Object(beside), None) => *schema = beside,
        _ => {}
    }
    if let Some(description) = description {
        schema.insert("description".to_owned(), description);
    }
    schema.insert("anyOf".to_owned(), schemas.into());
}

fn merge(inside: &mut Map<String, Value>, beside: &Map<String, Value>) {
    for (keyword, beside) in beside {
        match (keyword.as_str(), inside.get_mut(keyword), beside) {
            (_, None, beside) => {
                inside.insert(keyword.clone(), beside.clone());
            }
            ("properties", Some(Value::Object(inside)), Value::Object(beside)) => {
                for (name, property) in beside {
                    inside
                        .entry(name.clone())
                        .or_insert_with(|| property.clone());
                }
            }
            ("required", Some(Value::Array(inside)), Value::Array(beside)) => {
                for name in beside {
                    if !inside.contains(name) {
                        inside.push(name.clone());
                    }
                }
            }
            _ => {}
        }
    }
}

/// Lets an object have only the properties its schema names, which both
/// vendors require.
fn close(schema: &mut Map<String, Value>) {
    let is_object = match schema.get("type") {
        None => schema.contains_key("properties"),
        types => strings(types).any(|name| name == "object"),
    };
    if is_object {
        schema.insert("additionalProperties".to_owned(), false.into());
    }
}

/// Checks that `value` satisfies `schema`, and otherwise says how it does
/// not.
///
/// It checks every keyword of the profile except `format`, and an
/// `additionalProperties` of false. A violation names a place and a rule from
/// the schema, and repeats nothing the model wrote, so it can be logged. It
/// gives the first [`MOST_VIOLATIONS`], each cut to [`LONGEST_VIOLATION`]
/// characters, and how many more there are.
pub(super) fn check(schema: &Value, value: &Value) -> Result<(), String> {
    let mut broken = Broken::described();
    find(schema, value, "", &mut broken);
    if broken.count == 0 {
        return Ok(());
    }
    let more = broken.count - broken.described.len();
    let mut violation = broken.described.join("; ");
    if more > 0 {
        violation.push_str(&format!("; and {more} more"));
    }
    Err(violation)
}

/// The violations found so far: how many, and the first few in words. Only
/// those few are ever written out.
struct Broken {
    count: usize,
    described: Vec<String>,
    /// The most to describe.
    most: usize,
}

impl Broken {
    /// Describes none.
    fn counted() -> Broken {
        Broken {
            count: 0,
            described: Vec::new(),
            most: 0,
        }
    }

    /// Describes the first [`MOST_VIOLATIONS`].
    fn described() -> Broken {
        Broken {
            most: MOST_VIOLATIONS,
            ..Broken::counted()
        }
    }

    fn is_full(&self) -> bool {
        self.described.len() >= self.most
    }

    fn add(&mut self, describe: impl FnOnce() -> String) {
        if !self.is_full() {
            let whole = describe();
            let mut violation: String = whole.chars().take(LONGEST_VIOLATION).collect();
            if violation.len() < whole.len() {
                violation.push_str("...");
            }
            self.described.push(violation);
        }
        self.count += 1;
    }
}

/// Adds each way `value`, which is at `at`, breaks `schema`.
fn find(schema: &Value, value: &Value, at: &str, broken: &mut Broken) {
    let place = if at.is_empty() { "the reply" } else { at };

    if let types @ Some(_) = schema.get("type")
        && !strings(types).any(|name| has_type(value, name))
    {
        // No rule for a value of another type says more.
        return broken.add(|| {
            let types: Vec<&str> = strings(types).collect();
            format!("{place} must be of type {}", types.join(" or "))
        });
    }
    if let Some(Value::Array(allowed)) = schema.get("enum")
        && !allowed.iter().any(|allowed| same(allowed, value))
    {
        broken.add(|| format!("{place} must be one of {}", schema["enum"]));
    }
    if let Some(constant) = schema.get("const")
        && !same(constant, value)
    {
        broken.add(|| format!("{place} must be {constant}"));
    }
    if let Some(Value::Array(schemas)) = schema.get("anyOf") {
        find_any_of(schemas, value, at, broken);
    }

    let mut bound = |keyword, measure: &Number, holds: fn(Ordering) -> bool, rule: &str| {
        if let Some(Value::Number(bound)) = schema.get(keyword)
            && !holds(compare(measure, bound))
        {
            broken.add(|| format!("{place} must {}", rule.replace("{}", &bound.to_string())));
        }
    };
    match value {
        Value::Number(number) => {
            bound("minimum", number, Ordering::is_ge, "be at least {}");
            bound("maximum", number, Ordering::is_le, "be at most {}");
            bound(
                "exclusiveMinimum",
                number,
                Ordering::is_gt,
                "be more than {}",
            );
            bound(
                "exclusiveMaximum",
                number,
                Ordering::is_lt,
                "be less than {}",
            );
        }
        Value::String(text) => {
            // JSON Schema counts characters, not bytes.
            let length = &text.chars().count().into();
            let (least, most) = (
                "be at least {} characters long",
                "be at most {} characters long",
            );
            bound("minLength", length, Ordering::is_ge, least);
            bound("maxLength", length, Ordering::is_le, most);
        }
        Value::Array(items) => {
            let length = &items.len().into();
            bound(
                "minItems",
                length,
                Ordering::is_ge,
                "have at least {} items",
            );
            bound("maxItems", length, Ordering::is_le, "have at most {} items");
            if let Some(schema) = schema.get("items") {
                for (i, item) in items.iter().enumerate() {
                    find(schema, item, &format!("{at}/{i}"), broken);
                }
            }
        }
        Value::Object(object) => {
            for name in strings(schema.get("required")) {
                if !object.contains_key(name) {
                    broken.add(|| format!("{place} must have the property {}", Value::from(name)));
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object);
            let is_named = |name: &String| properties.is_some_and(|p| p.contains_key(name));
            if schema.get("additionalProperties") == Some(&Value::Bool(false))
                && !object.keys().all(is_named)
            {
                broken.add(|| format!("{place} must have only the properties its schema names"));
            }
            for (name, schema) in properties.into_iter().flatten() {
                if let Some(value) = object.get(name) {
                    let token = name.replace('~', "~0").replace('/', "~1");
                    find(schema, value, &format!("{at}/{token}"), broken);
                }
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
}

/// Adds one violation when `value` satisfies none of `schemas`, which says
/// how it breaks each.
fn find_any_of(schemas: &[Value], value: &Value, at: &str, broken: &mut Broken) {
    let mut each = Vec::new();
    for schema in schemas {
        let mut inside = if broken.is_full() {
            Broken::counted()
        } else {
            Broken::described()
        };
        find(schema, value, at, &mut inside);
        if inside.count == 0 {
            return;
        }
        each.push(inside);
    }
    broken.add(|| {
        let each: Vec<String> = each
            .iter()
            .map(|inside| format!("({})", inside.described.join("; ")))
            .collect();
        let place = if at.is_empty() { "the reply" } else { at };
        format!(
            "{place} fits none of its anyOf schemas: {}",
            each.join(" or ")
        )
    });
}

/// The strings of a keyword that holds one string or a list of them, such as
/// `type` or `required`.
fn strings(keyword: Option<&Value>) -> impl Iterator<Item = &str> {
    let (one, list) = match keyword {
        Some(Value::Array(list)) => (None, Some(list)),
        one => (one, None),
    };
    one.into_iter()
        .chain(list.into_iter().flatten())
        .filter_map(Value::as_str)
}

fn has_type(value: &Value, name: &str) -> bool {
    match name {
        "string" => value.is_string(),
        "number" => value.is_number(),
        // A whole number is an integer however it is written.
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0)
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

/// Whether two values are equal, where 1 and 1.0 are. `enum` and `const`
/// hold no objects or arrays, so those need no such rule.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => compare(a, b).is_eq(),
        _ => a == b,
    }
}

/// Compares two numbers, exactly when both are integers of one type.
fn compare(a: &Number, b: &Number) -> Ordering {
    if let (Some(a), Some(b)) = (a.as_i64(), b.as_i64()) {
        return a.cmp(&b);
    }
    if let (Some(a), Some(b)) = (a.as_u64(), b.as_u64()) {
        return a.cmp(&b);
    }
    // JSON has no NaN, so two numbers always compare.
    a.as_f64()
        .partial_cmp(&b.as_f64())
        .unwrap_or(Ordering::Equal)
}
