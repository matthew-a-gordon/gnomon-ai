//! JSON Schema for structured output, in the profile of ADR-0002.
//!
//! The schema a vendor is sent can be looser than the one asked for, because
//! [`violations`] checks every reply against the one asked for.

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

/// `schema` as Anthropic's structured output takes it: with no bounds,
/// nothing that constrains a value beside an `anyOf`, and every object
/// closed.
pub(super) fn for_anthropic(schema: &Value) -> Value {
    rewrite(schema, &|schema| {
        schema.retain(|keyword, _| !BOUNDS.contains(&keyword.as_str()));
        close(schema);
    })
}

/// `schema` as OpenAI's strict mode takes it: nothing that constrains a
/// value beside an `anyOf`, every object closed and every property required,
/// with each optional one a union with null. [`from_openai`] turns a reply
/// back.
pub(super) fn for_openai(schema: &Value) -> Value {
    rewrite(schema, &|schema| {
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
    })
}

/// A reply to [`for_openai`]'s schema, as a reply to `schema` itself: without
/// each optional property that is null, which is how strict mode leaves one
/// out. To the Store a null would end the property.
///
/// Strict mode cannot tell a property left out from one given as null, so an
/// optional property whose own schema allows null is left out too. A reply
/// that is not JSON comes back as it is.
pub(super) fn from_openai(schema: &Value, reply: &str) -> String {
    match serde_json::from_str(reply) {
        Ok(value) => without_nulls(schema, value).to_string(),
        Err(_) => reply.to_owned(),
    }
}

fn without_nulls(schema: &Value, mut value: Value) -> Value {
    let Value::Object(schema) = schema else {
        return value;
    };
    let schema = any_of_alone(schema.clone());
    if let Some(Value::Array(schemas)) = schema.get("anyOf") {
        // The value was written for the schema it comes closest to, whose
        // bounds it may break. OpenAI was sent each of them closed.
        return schemas
            .iter()
            .map(|schema| (schema, without_nulls(schema, value.clone())))
            .min_by_key(|(schema, value)| violations(&rewrite(schema, &close), value).len())
            .map_or(value, |(_, value)| value);
    }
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
    value
}

/// A copy of `schema` with `change` made to it and to each schema inside it,
/// the innermost first, each after [`any_of_alone`]. The names of properties
/// and the values of `enum` and `const` are not schemas, so `change` never
/// sees them.
fn rewrite(schema: &Value, change: &dyn Fn(&mut Map<String, Value>)) -> Value {
    let Value::Object(schema) = schema else {
        return schema.clone();
    };
    let mut schema = any_of_alone(schema.clone());
    for (keyword, value) in &mut schema {
        match (keyword.as_str(), value) {
            ("properties", Value::Object(properties)) => {
                for property in properties.values_mut() {
                    *property = rewrite(property, change);
                }
            }
            ("anyOf", Value::Array(schemas)) => {
                for schema in schemas {
                    *schema = rewrite(schema, change);
                }
            }
            ("items", items) => *items = rewrite(items, change),
            _ => {}
        }
    }
    change(&mut schema);
    Value::Object(schema)
}

/// `schema` with each keyword beside its `anyOf`, except a description, moved
/// into each schema of the `anyOf`. Anthropic refuses `type` or `properties`
/// beside an `anyOf`. Once objects are closed, one that names some properties
/// beside the `anyOf` and others inside it could hold neither.
///
/// `properties` and `required` are merged. Where both have any other keyword,
/// or both name a property, the one inside the `anyOf` is kept.
fn any_of_alone(mut schema: Map<String, Value>) -> Map<String, Value> {
    let Some(Value::Array(mut schemas)) = schema.remove("anyOf") else {
        return schema;
    };
    let mut alone = Map::new();
    if let Some(description) = schema.remove("description") {
        alone.insert("description".to_owned(), description);
    }
    for inside in schemas.iter_mut().filter_map(Value::as_object_mut) {
        for (keyword, beside) in &schema {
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
    alone.insert("anyOf".to_owned(), schemas.into());
    alone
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

/// Each way `value` breaks `schema`. It is empty when `value` satisfies it.
///
/// It checks every keyword of the profile except `format`, and an
/// `additionalProperties` of false. A violation names a place and a rule from
/// the schema, and repeats nothing the model wrote, so it can be logged.
pub(super) fn violations(schema: &Value, value: &Value) -> Vec<String> {
    violations_at(schema, value, "")
}

fn violations_at(schema: &Value, value: &Value, at: &str) -> Vec<String> {
    let place = if at.is_empty() { "the reply" } else { at };
    let mut broken = Vec::new();

    if let types @ Some(_) = schema.get("type")
        && !strings(types).any(|name| has_type(value, name))
    {
        let types: Vec<&str> = strings(types).collect();
        // No rule for a value of another type says more.
        return vec![format!("{place} must be of type {}", types.join(" or "))];
    }
    if let Some(Value::Array(allowed)) = schema.get("enum")
        && !allowed.iter().any(|allowed| same(allowed, value))
    {
        broken.push(format!("{place} must be one of {}", schema["enum"]));
    }
    if let Some(constant) = schema.get("const")
        && !same(constant, value)
    {
        broken.push(format!("{place} must be {constant}"));
    }
    if let Some(Value::Array(schemas)) = schema.get("anyOf") {
        let each: Vec<Vec<String>> = schemas
            .iter()
            .map(|schema| violations_at(schema, value, at))
            .collect();
        if !each.iter().any(Vec::is_empty) {
            let each: Vec<String> = each
                .iter()
                .map(|broken| format!("({})", broken.join("; ")))
                .collect();
            broken.push(format!(
                "{place} fits none of its anyOf schemas: {}",
                each.join(" or ")
            ));
        }
    }

    let mut bound = |keyword, measure: &Number, holds: fn(Ordering) -> bool, rule: &str| {
        if let Some(Value::Number(bound)) = schema.get(keyword)
            && !holds(compare(measure, bound))
        {
            let rule = rule.replace("{}", &bound.to_string());
            broken.push(format!("{place} must {rule}"));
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
                    broken.extend(violations_at(schema, item, &format!("{at}/{i}")));
                }
            }
        }
        Value::Object(object) => {
            for name in strings(schema.get("required")) {
                if !object.contains_key(name) {
                    let name = Value::from(name);
                    broken.push(format!("{place} must have the property {name}"));
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object);
            let is_named = |name: &String| properties.is_some_and(|p| p.contains_key(name));
            if schema.get("additionalProperties") == Some(&Value::Bool(false))
                && !object.keys().all(is_named)
            {
                broken.push(format!(
                    "{place} must have only the properties its schema names"
                ));
            }
            for (name, schema) in properties.into_iter().flatten() {
                if let Some(value) = object.get(name) {
                    let token = name.replace('~', "~0").replace('/', "~1");
                    broken.extend(violations_at(schema, value, &format!("{at}/{token}")));
                }
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
    broken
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
