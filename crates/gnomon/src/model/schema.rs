//! JSON Schema for structured output, in the profile of ADR-0002.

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

/// `schema` as Anthropic's structured output takes it: with no bounds, and
/// with every object closed.
pub(super) fn for_anthropic(schema: &Value) -> Value {
    rewrite(schema, &|schema| {
        schema.retain(|keyword, _| !BOUNDS.contains(&keyword.as_str()));
        close(schema);
    })
}

/// `schema` as OpenAI's strict mode takes it: every object closed and every
/// property required, with each optional one a union with null.
/// [`from_openai`] turns a reply back.
pub(super) fn for_openai(schema: &Value) -> Value {
    rewrite(schema, &|schema| {
        close(schema);
        let Some(Value::Object(mut properties)) = schema.remove("properties") else {
            return;
        };
        let names: Vec<String> = properties.keys().cloned().collect();
        let required: Vec<&Value> = schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        for (name, property) in &mut properties {
            if !required.iter().any(|required| *required == name) {
                *property = json!({"anyOf": [property.take(), {"type": "null"}]});
            }
        }
        schema.insert("required".to_owned(), names.into());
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
    match &mut value {
        Value::Object(object) => {
            if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
                for (name, property) in properties {
                    match object.get_mut(name) {
                        Some(Value::Null) if !required(schema).any(|r| r == name) => {
                            object.remove(name);
                        }
                        Some(value) => *value = without_nulls(property, value.take()),
                        None => {}
                    }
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
    // The schema the value was written for is the one it fits without its
    // nulls.
    schema
        .get("anyOf")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|schema| (schema, without_nulls(schema, value.clone())))
        .find(|(schema, value)| violation(schema, value).is_none())
        .map_or(value, |(_, value)| value)
}

/// A copy of `schema` with `change` made to it and to each schema inside it,
/// the innermost first. The names of properties and the values of `enum` and
/// `const` are not schemas, so `change` never sees them.
fn rewrite(schema: &Value, change: &dyn Fn(&mut Map<String, Value>)) -> Value {
    let Value::Object(schema) = schema else {
        return schema.clone();
    };
    let mut schema = schema.clone();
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

/// Lets an object have only the properties its schema names, which both
/// vendors require.
fn close(schema: &mut Map<String, Value>) {
    let is_object = match schema.get("type") {
        Some(Value::Array(types)) => types.iter().any(|name| name == "object"),
        Some(name) => name == "object",
        None => schema.contains_key("properties"),
    };
    if is_object {
        schema.insert("additionalProperties".to_owned(), false.into());
    }
}

/// How `value` breaks `schema`, or `None` when it satisfies it.
///
/// It checks every keyword of the profile except `format`. An object whose
/// schema has `properties` may hold no other property, as both adapters ask.
/// The violation names places and bounds from the schema, and repeats nothing
/// the model wrote, so it can be logged.
pub(super) fn violation(schema: &Value, value: &Value) -> Option<String> {
    violation_at(schema, value, "")
}

fn violation_at(schema: &Value, value: &Value, at: &str) -> Option<String> {
    let broken = |rule: String| {
        let place = if at.is_empty() { "the reply" } else { at };
        Some(format!("{place} {rule}"))
    };
    let bound = |keyword: &str| schema.get(keyword).filter(|bound| bound.is_number());

    if let Some(types) = schema.get("type") {
        let types: Vec<&str> = match types {
            Value::Array(types) => types.iter().filter_map(Value::as_str).collect(),
            one => one.as_str().into_iter().collect(),
        };
        if !types.iter().any(|name| has_type(value, name)) {
            return broken(format!("must be of type {}", types.join(" or ")));
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.iter().any(|allowed| same(allowed, value))
    {
        return broken(format!("must be one of {}", schema["enum"]));
    }
    if let Some(constant) = schema.get("const")
        && !same(constant, value)
    {
        return broken(format!("must be {constant}"));
    }
    if let Some(schemas) = schema.get("anyOf").and_then(Value::as_array)
        && !schemas
            .iter()
            .any(|schema| violation(schema, value).is_none())
    {
        return broken("must satisfy one of its anyOf schemas".to_owned());
    }

    match value {
        Value::Number(number) => {
            for (keyword, words) in [
                ("minimum", "at least"),
                ("maximum", "at most"),
                ("exclusiveMinimum", "more than"),
                ("exclusiveMaximum", "less than"),
            ] {
                let Some(Value::Number(bound)) = bound(keyword) else {
                    continue;
                };
                let order = compare(number, bound);
                let holds = match keyword {
                    "minimum" => order.is_ge(),
                    "maximum" => order.is_le(),
                    "exclusiveMinimum" => order.is_gt(),
                    _ => order.is_lt(),
                };
                if !holds {
                    return broken(format!("must be {words} {bound}"));
                }
            }
        }
        Value::String(text) => {
            // JSON Schema counts characters, not bytes.
            let length = Number::from(text.chars().count());
            if let Some(Value::Number(bound)) = bound("minLength")
                && compare(&length, bound).is_lt()
            {
                return broken(format!("must be at least {bound} characters long"));
            }
            if let Some(Value::Number(bound)) = bound("maxLength")
                && compare(&length, bound).is_gt()
            {
                return broken(format!("must be at most {bound} characters long"));
            }
        }
        Value::Array(items) => {
            let length = Number::from(items.len());
            if let Some(Value::Number(bound)) = bound("minItems")
                && compare(&length, bound).is_lt()
            {
                return broken(format!("must have at least {bound} items"));
            }
            if let Some(Value::Number(bound)) = bound("maxItems")
                && compare(&length, bound).is_gt()
            {
                return broken(format!("must have at most {bound} items"));
            }
            if let Some(schema) = schema.get("items") {
                return items
                    .iter()
                    .enumerate()
                    .find_map(|(i, item)| violation_at(schema, item, &format!("{at}/{i}")));
            }
        }
        Value::Object(object) => {
            if let Some(missing) = required(schema).find(|name| !object.contains_key(*name)) {
                return broken(format!("must have the property {}", Value::from(missing)));
            }
            if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
                if !object.keys().all(|name| properties.contains_key(name)) {
                    return broken("must have only the properties its schema names".to_owned());
                }
                return properties.iter().find_map(|(name, schema)| {
                    let token = name.replace('~', "~0").replace('/', "~1");
                    violation_at(schema, object.get(name)?, &format!("{at}/{token}"))
                });
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
    None
}

/// The names of the properties `schema` requires.
fn required(schema: &Value) -> impl Iterator<Item = &str> {
    let names = schema.get("required").and_then(Value::as_array);
    names.into_iter().flatten().filter_map(Value::as_str)
}

fn has_type(value: &Value, name: &str) -> bool {
    match name {
        "string" => value.is_string(),
        "number" => value.is_number(),
        // A whole number is an integer however it is written.
        "integer" => value.is_i64() || value.is_u64() || value.as_f64().is_some_and(is_whole),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

fn is_whole(number: f64) -> bool {
    number.fract() == 0.0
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
