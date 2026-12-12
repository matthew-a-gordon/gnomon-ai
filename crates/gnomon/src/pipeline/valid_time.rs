//! Valid-time extraction and conversion (ADR-0008, #23).
//!
//! The model resolves a phrase such as "last March" against the Episode's
//! Reference time and returns each bound as an ISO string at the stated
//! granularity and a precision. The code here checks that the string and the
//! precision agree and converts the string to the start of its period in
//! UTC. It never trusts the model's date arithmetic: a pair that disagrees
//! is stored as `unknown`.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::Offset;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Bound, EpisodeId, Precision, ValidTime};

/// One bound as the model returns it.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct StatedBound {
    #[serde(default)]
    value: Option<String>,
    precision: String,
}

impl StatedBound {
    fn read(&self) -> BoundReading {
        read_bound(self.value.as_deref().unwrap_or(""), &self.precision)
    }
}

/// The JSON Schema of one bound in the Edge reply. It sets no length or
/// numeric bound, so Anthropic's structured output accepts it as it is.
pub(super) fn bound_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "value": { "type": "string" },
            "precision": {
                "type": "string",
                "enum": ["unknown", "year", "month", "day", "instant"]
            }
        },
        "required": ["value", "precision"],
        "additionalProperties": false
    })
}

/// What a bound's string and precision make together.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BoundReading {
    /// The bound: `Unknown` when the precision says so.
    Read(Bound),
    /// The string does not have the granularity the precision states, or is
    /// not a date. The reason holds no text of the Episode.
    Disagrees(&'static str),
}

/// Checks `value` against `precision` and converts it.
///
/// `precision` is `unknown`, `year`, `month`, `day` or `instant`. A `year`
/// is read from `2024`, a `month` from `2024-03`, a `day` from `2024-03-09`
/// and an `instant` from a date with a time, `2024-03-09T10:15:30`, with a
/// `Z` or an offset. A period reads as its start in UTC. A string with no
/// timezone is read as UTC, and one with an offset is moved to UTC. The
/// `value` of an `unknown` bound is not read.
pub fn read_bound(value: &str, precision: &str) -> BoundReading {
    use BoundReading::{Disagrees, Read};
    let value = value.trim();
    let period = |precision: Precision, date: Option<Date>| match date {
        Some(date) => match Offset::UTC.to_timestamp(date.at(0, 0, 0, 0)) {
            Ok(at) => Read(Bound::Period { at, precision }),
            Err(_) => Disagrees("out of range"),
        },
        None => Disagrees("not a date at this precision"),
    };
    match precision {
        "unknown" => Read(Bound::Unknown),
        "year" => period(
            Precision::Year,
            digits(value, 4).and_then(|y| Date::new(y as i16, 1, 1).ok()),
        ),
        "month" => period(Precision::Month, month(value)),
        "day" => period(Precision::Day, day(value)),
        "instant" => match instant(value) {
            Some(at) => Read(Bound::At(at)),
            None => Disagrees("not an instant"),
        },
        _ => Disagrees("unknown precision"),
    }
}

/// `n` ASCII digits, as a number.
fn digits(s: &str, n: usize) -> Option<i32> {
    (s.len() == n && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

fn month(s: &str) -> Option<Date> {
    let (year, month) = s.split_once('-')?;
    Date::new(digits(year, 4)? as i16, digits(month, 2)? as i8, 1).ok()
}

fn day(s: &str) -> Option<Date> {
    let (year_month, day) = s.rsplit_once('-')?;
    let (year, month) = year_month.split_once('-')?;
    Date::new(
        digits(year, 4)? as i16,
        digits(month, 2)? as i8,
        digits(day, 2)? as i8,
    )
    .ok()
}

fn instant(s: &str) -> Option<Timestamp> {
    // A date and a time, or the string is not an instant.
    if !s.contains('T') {
        return None;
    }
    if let Ok(t) = s.parse::<Timestamp>() {
        return Some(t);
    }
    // No timezone is stated, so read it as UTC.
    let civil: DateTime = s.parse().ok()?;
    Offset::UTC.to_timestamp(civil).ok()
}

/// The Valid time the model stated for an Edge, checked and converted.
///
/// A bound that disagrees with its precision is `unknown`, and the
/// disagreement is logged with the Episode ID. So is an end that does not
/// come after the start, which is dropped to `unknown`, because no Version
/// can hold over an empty period.
pub(super) fn valid_time(
    episode: EpisodeId,
    from: Option<&StatedBound>,
    to: Option<&StatedBound>,
) -> ValidTime {
    let read =
        |side: &'static str, stated: Option<&StatedBound>| match stated.map(|s| (s, s.read())) {
            None => Bound::Unknown,
            Some((_, BoundReading::Read(bound))) => bound,
            Some((stated, BoundReading::Disagrees(reason))) => {
                disagreement(episode, side, reason, stated);
                Bound::Unknown
            }
        };
    let from_bound = read("valid_from", from);
    let mut to_bound = read("valid_to", to);
    if let (Some(start), Some(end)) = (start(from_bound), start(to_bound))
        && end <= start
    {
        if let Some(stated) = to {
            disagreement(episode, "valid_to", "not after the start", stated);
        }
        to_bound = Bound::Unknown;
    }
    ValidTime {
        from: from_bound,
        to: to_bound,
    }
}

pub(super) fn start(bound: Bound) -> Option<Timestamp> {
    match bound {
        Bound::Unknown => None,
        Bound::At(t) => Some(t),
        Bound::Period { at, .. } => Some(at),
    }
}

fn disagreement(episode: EpisodeId, side: &str, reason: &str, stated: &StatedBound) {
    // Both fields come from the model, which read the Episode, so the log
    // holds neither: the precision only if it is a known one, and the
    // value's length.
    let precision = match stated.precision.as_str() {
        known @ ("unknown" | "year" | "month" | "day" | "instant") => known,
        _ => "other",
    };
    let value_length = stated.value.as_deref().map_or(0, |v| v.chars().count());
    tracing::warn!(
        episode = %episode,
        bound = side,
        precision,
        value_length,
        reason,
        "a Valid-time bound disagrees with its precision, so it is stored as unknown"
    );
}
