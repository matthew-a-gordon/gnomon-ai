//! JSON Schema for structured output, in the profile of ADR-0002.
//!
//! The schema a vendor is sent can be looser than the one asked for, because
//! [`check`] checks every reply against the one asked for. It is never
//! stricter, except that its objects are closed, as both vendors require. A
//! closed object names every property that the schema asked for names there.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::mem::discriminant;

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
/// a whole `enum`, and the violations of every schema of an `anyOf`.
const LONGEST_VIOLATION: usize = 500;

/// The least room, in characters, that [`share`] gives a part when it has
/// that much. It holds a broken bound and the end of its place, even in
/// brackets.
const LEAST_SHARE: usize = 60;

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

/// The property of the object that [`for_openai`] puts a schema in.
const REPLY: &str = "reply";

/// Whether [`for_openai`] puts `schema` in an object. OpenAI's root must be
/// an object and not an `anyOf`.
fn is_wrapped(schema: &Value) -> bool {
    schema.get("anyOf").is_some()
}

/// `schema` as OpenAI's strict mode takes it: [`spread`], with every object
/// closed and every property required, and each optional one a union with
/// null. A schema with an `anyOf` at its root is sent as the one property of
/// an object. [`from_openai`] turns a reply back.
pub(super) fn for_openai(schema: &Value) -> Value {
    let mut schema = if is_wrapped(schema) {
        spread(&json!({"type": "object", "properties": {REPLY: schema}, "required": [REPLY]}))
    } else {
        spread(schema)
    };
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

/// A reply to [`for_openai`]'s schema, as a reply to `schema` itself: out of
/// the object that a schema with an `anyOf` is sent in, and without each
/// optional property that is null, which is how strict mode leaves one out.
/// To the Store a null would end the property.
///
/// Strict mode cannot tell a property left out from one given as null, so an
/// optional property whose own schema allows null is left out too. So is a
/// null with a name its closed object does not have, which only an endpoint
/// that is not strict lets a model write. A reply that is not JSON comes back
/// as it is.
pub(super) fn from_openai(schema: &Value, reply: &str) -> String {
    let Ok(written) = serde_json::from_str::<Value>(reply) else {
        return reply.to_owned();
    };
    // An endpoint that is not strict can reply without the object, and the
    // schema can have a property with its name. A tie goes to the first.
    let inside = match &written {
        Value::Object(object) if is_wrapped(schema) && object.len() == 1 => object.get(REPLY),
        _ => None,
    };
    let schema = as_sent(schema);
    inside
        .into_iter()
        .chain([&written])
        .min_by_key(|value| distance(&schema, &without_nulls(&schema, value, false)))
        .map_or(Value::Null, |value| without_nulls(&schema, value, true))
        .to_string()
}

/// `value`, written for `schema`, without each optional property that is
/// null.
///
/// A null that its closed object does not name is also left out when
/// `others` is true. It counts when the nearest schema of an `anyOf` is
/// chosen, because another may require it, so `others` is false until then.
fn without_nulls(schema: &Value, value: &Value, others: bool) -> Value {
    let value = match value {
        Value::Object(object) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let is_closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
            let mut kept = Map::new();
            for (name, value) in object {
                let property = properties.and_then(|properties| properties.get(name));
                let is_left_out = value.is_null()
                    && match property {
                        Some(_) => !strings(schema.get("required")).any(|r| r == name),
                        None => others && is_closed,
                    };
                if !is_left_out {
                    let value = match property {
                        Some(property) => without_nulls(property, value, others),
                        None => value.clone(),
                    };
                    kept.insert(name.clone(), value);
                }
            }
            kept.into()
        }
        Value::Array(elements) => match schema.get("items") {
            Some(items) => elements
                .iter()
                .map(|element| without_nulls(items, element, others))
                .collect(),
            None => value.clone(),
        },
        scalar => scalar.clone(),
    };
    // The value was written for the schema it is nearest to, though it may
    // break any number of its bounds.
    let schemas = schema.get("anyOf").and_then(Value::as_array);
    let nearest = schemas
        .into_iter()
        .flatten()
        .map(|schema| (schema, without_nulls(schema, &value, false)))
        .min_by_key(|(schema, value)| distance(schema, value));
    // Only `others` takes more work, so it does not double at each level.
    match nearest {
        Some((schema, _)) if others => without_nulls(schema, &value, true),
        Some((_, value)) => value,
        None => value,
    }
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
/// It leaves alone an `anyOf` that [`spread`] did, with all inside it.
fn change_each(schema: &mut Value, change: &dyn Fn(&mut Map<String, Value>)) {
    if let Value::Object(schema) = schema {
        let is_spread = !schema.contains_key("anyOf")
            || schema
                .keys()
                .all(|keyword| ["anyOf", "description"].contains(&keyword.as_str()));
        if !is_spread {
            return;
        }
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
/// is left as it is, and no object in it is closed. Both vendors refuse an
/// object that is not closed.
fn spread(schema: &Value) -> Value {
    let mut schema = schema.clone();
    spread_within(&mut schema, &mut { MOST_COPIED });
    schema
}

/// [`spread`] for `schema` and each schema inside it.
fn spread_within(schema: &mut Value, left: &mut usize) {
    if let Value::Object(schema) = schema {
        spread_one(schema, left);
        for schema in inside(schema) {
            spread_within(schema, left);
        }
    }
}

/// `schema` with the objects that both vendors are sent, and its bounds:
/// [`spread`], with every object closed.
fn as_sent(schema: &Value) -> Value {
    let mut schema = spread(schema);
    change_each(&mut schema, &close);
    schema
}

/// [`spread`] for the `anyOf` of `schema` itself.
fn spread_one(schema: &mut Map<String, Value>, left: &mut usize) {
    let Some(Value::Array(schemas)) = schema.get("anyOf") else {
        return;
    };
    let mut schemas = schemas.clone();
    let mut beside = schema.clone();
    beside.remove("anyOf");
    let description = beside.remove_entry("description");
    let mut rest = *left;
    for inside in &mut schemas {
        if merge(inside, &beside, &mut rest).is_none() {
            return;
        }
    }
    *left = rest;
    *schema = description.into_iter().collect();
    schema.insert("anyOf".to_owned(), schemas.into());
}

/// Adds the keywords of `beside` to `inside`, so that it takes every value
/// that satisfies both, even once its objects are closed. So it names every
/// property that either names, and requires each that either requires. It can
/// take other values too: where both have any other keyword that names no
/// property, such as a bound, the one in `inside` is kept.
///
/// Takes the size of each copy from `left` before it is made. Returns `None`,
/// with the merge half done, when there is not enough.
fn merge(inside: &mut Value, beside: &Map<String, Value>, left: &mut usize) -> Option<()> {
    beside
        .iter()
        .try_for_each(|(keyword, value)| merge_keyword(inside, keyword, value, left))
}

fn merge_keyword(
    inside: &mut Value,
    keyword: &str,
    beside: &Value,
    left: &mut usize,
) -> Option<()> {
    let Value::Object(inside) = inside else {
        return Some(());
    };
    let Some(kept) = inside.get_mut(keyword) else {
        inside.insert(keyword.to_owned(), copy(keyword, beside, left)?);
        return Some(());
    };
    match (keyword, kept, beside) {
        ("properties", Value::Object(kept), Value::Object(beside)) => {
            for (name, beside) in beside {
                match (kept.get_mut(name), beside) {
                    (Some(kept), Value::Object(beside)) => merge(kept, beside, left)?,
                    (Some(_), _) => {}
                    (None, beside) => {
                        kept.insert(name.clone(), copy(name, beside, left)?);
                    }
                }
            }
        }
        ("required", Value::Array(kept), Value::Array(beside)) => {
            for name in beside {
                if !kept.contains(name) {
                    kept.push(copy("", name, left)?);
                }
            }
        }
        ("items", kept, Value::Object(beside)) => merge(kept, beside, left)?,
        // Each schema of one goes with each of the other, so that each names
        // the properties of both. This puts the other inside each, and
        // spreading each then puts its own keywords inside the other.
        ("anyOf", Value::Array(schemas), Value::Array(others))
            if others.iter().any(names_properties) =>
        {
            for schema in schemas {
                merge_keyword(schema, "anyOf", beside, left)?;
            }
        }
        _ => {}
    }
    Some(())
}

/// Whether `schema`, or a schema inside it, names a property.
fn names_properties(schema: &Value) -> bool {
    let any = |keyword| {
        let schemas = schema.get(keyword).and_then(Value::as_array);
        schemas.is_some_and(|schemas| schemas.iter().any(names_properties))
    };
    schema.get("properties").is_some()
        || any("anyOf")
        || schema.get("items").is_some_and(names_properties)
}

/// A copy of the `value` of `name`. It first takes the size of both, with the
/// colon and comma, from `left`.
fn copy(name: &str, value: &Value, left: &mut usize) -> Option<Value> {
    let size = Value::from(name).to_string().len() + value.to_string().len() + 2;
    *left = left.checked_sub(size)?;
    Some(value.clone())
}

/// Lets an object have only the properties its schema names, which both
/// vendors require.
fn close(schema: &mut Map<String, Value>) {
    if is_object(schema) {
        schema.insert("additionalProperties".to_owned(), false.into());
    }
}

/// Whether `schema` is one for objects, which the vendors take only closed.
fn is_object(schema: &Map<String, Value>) -> bool {
    match schema.get("type") {
        None => schema.contains_key("properties"),
        types => strings(types).any(|name| name == "object"),
    }
}

/// Closes the top level of a reply, when its schema has `properties`. The
/// Store refuses a property that the Kind does not have, and a Kind cannot
/// close itself. As in the Store, an object inside a property's value stays
/// open unless its schema closes it.
///
/// `beside` is the properties named beside the `anyOf` that `schema` is in,
/// if it is in one. Each schema of an `anyOf` takes those and its own, unless
/// it closes itself, which leaves only its own.
fn close_top(schema: &mut Value, beside: Option<&Map<String, Value>>) {
    let Value::Object(schema) = schema else {
        return;
    };
    if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
        return;
    }
    if let Some(beside) = beside
        && let Value::Object(named) = schema.entry("properties").or_insert_with(|| json!({}))
    {
        for name in beside.keys() {
            // Its value is checked beside the `anyOf`.
            named.entry(name.clone()).or_insert_with(|| json!({}));
        }
    }
    let named = schema.get("properties").and_then(Value::as_object).cloned();
    if let Some(Value::Array(schemas)) = schema.get_mut("anyOf") {
        for inside in schemas {
            close_top(inside, named.as_ref());
        }
    } else if named.is_some() {
        schema.insert("additionalProperties".to_owned(), false.into());
    }
}

/// Checks that `value` satisfies `schema`, and otherwise says how it does
/// not.
///
/// It checks every keyword of the profile except `format`, and an
/// `additionalProperties` of false. It is stricter than `schema` in two ways:
/// [`close_top`] and [`find_written_for`].
///
/// A violation names a place and a rule from the schema, and repeats nothing
/// the model wrote, so it can be logged. The text gives at most
/// [`MOST_VIOLATIONS`], each in at most [`LONGEST_VIOLATION`] characters, and
/// how many more there are. Those of the least [`Rank`] are given, and inside
/// an `anyOf`, the schemas the value is nearest to get room first.
pub(super) fn check(schema: &Value, value: &Value) -> Result<(), String> {
    let sent = as_sent(schema);
    let mut schema = schema.clone();
    close_top(&mut schema, None);
    let mut broken = Broken::default();
    find(&schema, Some(&sent), value, "", &mut broken);
    if broken.count == 0 {
        return Ok(());
    }
    let described = broken.kept.iter().map(|v| v.describe(LONGEST_VIOLATION));
    let mut violations = described.collect::<Vec<_>>().join("; ");
    let more = broken.count - broken.kept.len();
    if more > 0 {
        violations.push_str(&format!("; and {more} more"));
    }
    Err(violations)
}

/// How far a value is from a schema, where each field counts only when those
/// before it are equal.
///
/// A vendor may hold a reply to the shape of the schema it was sent and not
/// to its bounds, so any number of broken bounds is nearer than one misfit.
/// An endpoint that does neither can leave out a required property, so any
/// number of those is nearer than one misfit too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Distance {
    /// How many values the schema has no place for: each that breaks a
    /// `type`, an `enum` or a `const`, and each with a name its object's
    /// schema does not have, with every value inside it. An object that is
    /// open takes such a name, but was not written for it.
    misfits: usize,
    /// How many required properties are missing.
    missing: usize,
    /// How many bounds are broken.
    bounds: usize,
}

impl Distance {
    /// The order in which schemas of an `anyOf` that a value satisfies none
    /// of are told to the model. When two have as many misfits, it is told a
    /// broken bound, which it may never have been sent.
    fn telling(self) -> (usize, bool, Distance) {
        (self.misfits, self.bounds == 0, self)
    }
}

fn distance(schema: &Value, value: &Value) -> Distance {
    let mut broken = Broken::default();
    find(schema, None, value, "", &mut broken);
    broken.distance
}

/// The violations found so far: how many there are, how far they put the
/// value from its schema, and a few of them. [`check`] puts into words only
/// those kept once every violation is found.
#[derive(Default)]
struct Broken<'a> {
    count: usize,
    distance: Distance,
    /// At most [`MOST_VIOLATIONS`], of the least [`Rank`], in the order they
    /// were found.
    kept: Vec<Violation<'a>>,
}

/// How little a violation tells the model that it was not told. The least
/// rank tells it the most. An array can break one rule in each element, and
/// the model may never have been sent a bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    novelty: Novelty,
    has_no_bound: bool,
}

/// What a violation has that those kept before it do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Novelty {
    /// Its rule is new.
    Rule,
    /// Its rule is an `anyOf` that a kept one broke too, but a rule inside
    /// that is new.
    Inside,
    /// Only its place is new.
    Place,
}

/// One violation, not yet in words.
struct Violation<'a> {
    /// The schema that has the rule.
    schema: &'a Value,
    place: String,
    rule: Rule<'a>,
    rank: Rank,
}

/// The rule of a schema that a value breaks.
enum Rule<'a> {
    Type(&'a Value),
    Enum(&'a Value),
    Const(&'a Value),
    Required(&'a str),
    OnlyNamed,
    /// A bound, with the words for it, where `{}` stands for its number.
    Bound(&'static str, &'a Number),
    /// How the value breaks each schema of an `anyOf`.
    AnyOf(Vec<Broken<'a>>),
}

impl<'a> Broken<'a> {
    fn add(&mut self, schema: &'a Value, at: &str, rule: Rule<'a>, distance: Distance) {
        self.count += 1;
        self.distance.misfits += distance.misfits;
        self.distance.missing += distance.missing;
        self.distance.bounds += distance.bounds;

        let mut violation = Violation {
            schema,
            place: String::new(),
            rule,
            rank: Rank {
                novelty: Novelty::Rule,
                has_no_bound: distance.bounds == 0,
            },
        };
        violation.rank.novelty = self.novelty(&violation);
        if self.kept.len() >= MOST_VIOLATIONS {
            // Of those of the greatest rank, this is the last.
            let greatest = self.kept.iter().enumerate().max_by_key(|(_, v)| v.rank);
            match greatest {
                Some((i, greatest)) if greatest.rank > violation.rank => self.kept.remove(i),
                _ => return,
            };
        }
        violation.place = at.to_owned();
        self.kept.push(violation);
    }

    /// What `violation` has that those kept do not.
    fn novelty(&self, violation: &Violation) -> Novelty {
        if !self.kept.iter().any(|kept| kept.has_rule_of(violation)) {
            return Novelty::Rule;
        }
        let kept: Vec<_> = self.kept.iter().flat_map(Violation::to_tell).collect();
        let is_kept = |inside: &&Violation| kept.iter().any(|kept| kept.has_rule_of(inside));
        if violation.to_tell().iter().all(is_kept) {
            Novelty::Place
        } else {
            Novelty::Inside
        }
    }

    /// The violations in words, those of the least rank first to get room.
    fn describe(&self, most: usize) -> String {
        share(&self.kept, |v| v.rank, Violation::describe, "; ", most)
    }
}

/// Of the schemas of an `anyOf` that a value satisfies none of, the one to
/// tell the model about first.
fn first_to_tell<'b, 'a>(each: &'b [Broken<'a>]) -> Option<&'b Broken<'a>> {
    each.iter().min_by_key(|broken| broken.distance.telling())
}

impl<'a> Violation<'a> {
    /// Whether the two break one rule of one schema.
    fn has_rule_of(&self, other: &Violation) -> bool {
        std::ptr::eq(self.schema, other.schema)
            && match (&self.rule, &other.rule) {
                (Rule::Required(name), Rule::Required(other)) => name == other,
                (Rule::Bound(words, _), Rule::Bound(other, _)) => words == other,
                (rule, other) => discriminant(rule) == discriminant(other),
            }
    }

    /// This violation, or, when it is of an `anyOf`, those of the schema of
    /// it to tell first.
    fn to_tell(&self) -> Vec<&Violation<'a>> {
        match &self.rule {
            Rule::AnyOf(each) => {
                let first = first_to_tell(each).into_iter();
                let kept = first.flat_map(|broken| &broken.kept);
                kept.flat_map(Violation::to_tell).collect()
            }
            _ => vec![self],
        }
    }

    /// The violation in at most `most` characters. A place is cut before a
    /// rule, and a long rule, such as an `enum`, is cut too. An `anyOf` with
    /// too little room for its schemas gives only the one to tell first.
    fn describe(&self, most: usize) -> String {
        let place = match self.place.as_str() {
            "" => "the reply",
            place => place,
        };
        let rule = match &self.rule {
            Rule::Type(types) => {
                let types: Vec<&str> = strings(Some(types)).collect();
                format!("must be of type {}", types.join(" or "))
            }
            Rule::Enum(allowed) => format!("must be one of {allowed}"),
            Rule::Const(constant) => format!("must be {constant}"),
            Rule::Required(name) => format!("must have the property {}", Value::from(*name)),
            Rule::OnlyNamed => "must have only the properties its schema names".to_owned(),
            Rule::Bound(words, bound) => {
                format!("must {}", words.replace("{}", &bound.to_string()))
            }
            Rule::AnyOf(each) => {
                let place = cut_start(place, most / 4);
                let start = format!("{place} fits none of its anyOf schemas: ");
                let room = most.saturating_sub(start.chars().count());
                return match first_to_tell(each) {
                    Some(first) if room < LEAST_SHARE => first.describe(most),
                    _ => {
                        let in_brackets = |broken: &Broken, most: usize| {
                            format!("({})", broken.describe(most.saturating_sub(2)))
                        };
                        let each = share(each, |b| b.distance.telling(), in_brackets, " or ", room);
                        format!("{start}{each}")
                    }
                };
            }
        };
        let room = most.saturating_sub(rule.chars().count() + 1);
        let place = cut_start(place, room.max(most / 4));
        cut_end(&format!("{place} {rule}"), most)
    }
}

/// Writes `parts` in order, with `between` between them, in at most `most`
/// characters. `write` is given a part and the most characters it may use.
///
/// The parts of the least `rank` share the room, and those of the next share
/// what they leave. When less than [`LEAST_SHARE`] is left, the rest are left
/// out, and the text ends with "...". With too little room for that, the
/// first part is all there is, and has all of it.
fn share<T, R: Ord>(
    parts: &[T],
    rank: impl Fn(&T) -> R,
    write: impl Fn(&T, usize) -> String,
    between: &str,
    most: usize,
) -> String {
    const LEFT_OUT: &str = "...";
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by_key(|&i| rank(&parts[i]));

    let least = LEAST_SHARE + between.len();
    if let Some(&first) = order.first()
        && (parts.len() == 1 || most < least + LEFT_OUT.len())
    {
        return write(&parts[first], most);
    }
    let mut left = most.saturating_sub(LEFT_OUT.len());
    let mut written = BTreeMap::new();
    for (next, &i) in order.iter().enumerate() {
        if left < least {
            break;
        }
        let this = rank(&parts[i]);
        let peers = order[next..]
            .iter()
            .take_while(|&&other| rank(&parts[other]) == this)
            .count();
        let room = (left / peers).max(least);
        let text = write(&parts[i], room - between.len());
        left = left.saturating_sub(text.chars().count() + between.len());
        written.insert(i, text);
    }
    let is_whole = written.len() == parts.len();
    let mut written: Vec<String> = written.into_values().collect();
    if !is_whole {
        written.push(LEFT_OUT.to_owned());
    }
    written.join(between)
}

/// The start of `text`, in at most `most` characters.
fn cut_end(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let start: String = text.chars().take(most.saturating_sub(3)).collect();
    format!("{start}...")
}

/// The end of `text`, in at most `most` characters. The end of a place says
/// the most.
fn cut_start(text: &str, most: usize) -> String {
    let length = text.chars().count();
    if length <= most {
        return text.to_owned();
    }
    let end: String = text.chars().skip(length - most.saturating_sub(3)).collect();
    format!("...{end}")
}

/// Adds each way `value`, which is at `at`, breaks `schema`. `sent` is
/// `schema` in [`as_sent`], for [`find_written_for`], or `None` where that is
/// not to be used or `sent` has no one schema for `schema`.
fn find<'a>(
    schema: &'a Value,
    sent: Option<&'a Value>,
    value: &Value,
    at: &str,
    broken: &mut Broken<'a>,
) {
    let misfits = |misfits| Distance {
        misfits,
        ..Distance::default()
    };
    let bounds_before = broken.distance.bounds;

    if let Some(types) = schema.get("type")
        && !strings(Some(types)).any(|name| has_type(value, name))
    {
        // The value may break an `enum`, a `const` or an `anyOf` too, but
        // only its type is named.
        return broken.add(schema, at, Rule::Type(types), misfits(size(value)));
    }
    if let Some(allowed @ Value::Array(values)) = schema.get("enum")
        && !values.iter().any(|allowed| same(allowed, value))
    {
        broken.add(schema, at, Rule::Enum(allowed), misfits(size(value)));
    }
    if let Some(constant) = schema.get("const")
        && !same(constant, value)
    {
        broken.add(schema, at, Rule::Const(constant), misfits(size(value)));
    }
    let mut bound = |keyword, measure: &Number, holds: fn(Ordering) -> bool, words| {
        if let Some(Value::Number(bound)) = schema.get(keyword)
            && !holds(compare(measure, bound))
        {
            let distance = Distance {
                bounds: 1,
                ..Distance::default()
            };
            broken.add(schema, at, Rule::Bound(words, bound), distance);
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
                let sent = sent.and_then(|sent| sent.get("items"));
                for (i, item) in items.iter().enumerate() {
                    find(schema, sent, item, &format!("{at}/{i}"), broken);
                }
            }
        }
        Value::Object(object) => {
            for name in strings(schema.get("required")) {
                if !object.contains_key(name) {
                    let missing = Distance {
                        missing: 1,
                        ..Distance::default()
                    };
                    broken.add(schema, at, Rule::Required(name), missing);
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object);
            let is_named = |name: &str| properties.is_some_and(|p| p.contains_key(name));
            let others = object.iter().filter(|(name, _)| !is_named(name));
            let others = others.map(|(_, value)| size(value)).sum();
            if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                if others > 0 {
                    broken.add(schema, at, Rule::OnlyNamed, misfits(others));
                }
            } else if schema.get("anyOf").is_none() && schema.as_object().is_some_and(is_object) {
                // It is open, so this is no violation. Where there is an
                // `anyOf`, its schemas may name them.
                broken.distance.misfits += others;
            }
            let sent = sent.and_then(|sent| sent.get("properties"));
            for (name, schema) in properties.into_iter().flatten() {
                if let Some(value) = object.get(name) {
                    let sent = sent.and_then(|sent| sent.get(name));
                    let token = name.replace('~', "~0").replace('/', "~1");
                    find(schema, sent, value, &format!("{at}/{token}"), broken);
                }
            }
        }
        Value::Null | Value::Bool(_) => {}
    }

    // This adds one violation when the value satisfies none of the schemas.
    // It is last, when the bounds broken beside the `anyOf` are known.
    if let Some(Value::Array(schemas)) = schema.get("anyOf") {
        let mut each = Vec::new();
        for one in schemas {
            let mut inside = Broken::default();
            find(one, None, value, at, &mut inside);
            if inside.count == 0 {
                let beside = broken.distance.bounds - bounds_before;
                return find_written_for(schemas, sent, beside, value, at, broken);
            }
            each.push(inside);
        }
        let distance = each.iter().map(|broken| broken.distance).min();
        broken.add(schema, at, Rule::AnyOf(each), distance.unwrap_or_default());
    }
}

/// Adds a violation when `value`, which satisfies one of `schemas`, the
/// `anyOf` of a schema, was written for another and breaks a bound there. An
/// open object of an `anyOf` takes almost any object, and would hide that
/// bound.
///
/// `sent` is the schema with the `anyOf`, in [`as_sent`]. Its schemas are in
/// the same order. A value was written for the one it is nearest to, when that
/// has a place for all of it. Any other value is left as the Store would take
/// it.
///
/// Each schema in `sent` also has what was beside the `anyOf`. `beside` is how
/// many bounds the value breaks there, which are already added. So the bound
/// must be one that the schema itself has, or the value must break more.
fn find_written_for<'a>(
    schemas: &'a [Value],
    sent: Option<&'a Value>,
    beside: usize,
    value: &Value,
    at: &str,
    broken: &mut Broken<'a>,
) {
    let Some((sent, Value::Array(all))) = sent.and_then(|sent| Some((sent, sent.get("anyOf")?)))
    else {
        return;
    };
    let mut each = Vec::new();
    for one in all {
        let mut inside = Broken::default();
        find(one, None, value, at, &mut inside);
        each.push(inside);
    }
    let nearest = (0..each.len()).min_by_key(|&i| each[i].distance);
    let Some((i, schema)) = nearest.and_then(|i| Some((i, schemas.get(i)?))) else {
        return;
    };
    let distance = each[i].distance;
    if distance.misfits > 0 || distance.bounds == 0 {
        return;
    }
    let mut own = Broken::default();
    find(schema, Some(&all[i]), value, at, &mut own);
    if own.distance.bounds > 0 || distance.bounds > beside {
        broken.add(sent, at, Rule::AnyOf(each), distance);
    }
}

/// How many values `value` holds, with itself.
fn size(value: &Value) -> usize {
    1 + match value {
        Value::Array(elements) => elements.iter().map(size).sum(),
        Value::Object(object) => object.values().map(size).sum(),
        _ => 0,
    }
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
