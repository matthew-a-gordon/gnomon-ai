//! The precision the oracle tests expect of a Version's bounds, from the
//! Contributions alone (ADR-0008, #94). A bound takes the finest precision of
//! the Contributions that start there, for a start, or that end there, for an
//! end. Where none does, the Version starts or ends there because something
//! ended or began there, and the bound takes the finest precision of the
//! Contributions that meet it from the other side.
//!
//! The oracle tests put every bound on a whole day of the Valid-time axis, at
//! midnight UTC, and state it as an instant or as its day. A day starts at the
//! same instant, so only the precision differs.

use gnomon::{Bound, Precision, ValidTime};
use jiff::{SignedDuration, Timestamp};

/// Day `d` of the Valid-time axis, which may be fractional.
pub fn day(d: f64) -> Timestamp {
    "2024-01-01T00:00:00Z".parse::<Timestamp>().unwrap()
        + SignedDuration::from_mins((d * 1440.0) as i64)
}

/// The bounds one write states: each a whole day, or `None` when unknown,
/// and whether it is stated as its day rather than as an instant.
#[derive(Debug, Clone, Copy)]
pub struct DayBounds {
    pub from: Option<u32>,
    pub from_day: bool,
    pub to: Option<u32>,
    pub to_day: bool,
}

impl DayBounds {
    pub fn valid_time(self) -> ValidTime {
        ValidTime {
            from: bound(self.from, self.from_day),
            to: bound(self.to, self.to_day),
        }
    }
}

/// A bound on day `d`, as its day or as an instant.
fn bound(d: Option<u32>, as_day: bool) -> Bound {
    match d {
        None => Bound::Unknown,
        Some(d) if as_day => Bound::Period {
            at: day(f64::from(d)),
            precision: Precision::Day,
        },
        Some(d) => Bound::At(day(f64::from(d))),
    }
}

/// The Valid time and `uncertain` marker expected of the Version a read at
/// day `d` returned with Valid time `got`, given the bounds of every write
/// that remains. The instants come from the read, since the checks of values
/// cover them, and only the precisions come from the writes.
pub fn expected(writes: &[DayBounds], got: ValidTime, d: f64) -> (ValidTime, bool) {
    let day_of = |b: Bound| match b {
        Bound::Unknown => None,
        Bound::At(t) | Bound::Period { at: t, .. } => {
            Some(u32::try_from((t - day(0.0)).as_hours() / 24).unwrap())
        }
        _ => unreachable!("a bound the harness does not know: {b:?}"),
    };
    // Whether the writes that start (or end) on day `x` state it as a day,
    // or `None` when none does. The finest precision wins, so it is a day
    // only when every one does.
    let all_days_at = |x: u32, starts: bool| {
        let at_x: Vec<bool> = writes
            .iter()
            .filter(|w| if starts { w.from } else { w.to } == Some(x))
            .map(|w| if starts { w.from_day } else { w.to_day })
            .collect();
        (!at_x.is_empty()).then(|| at_x.iter().all(|&d| d))
    };
    // Whether a Version's bound `b` reads as a day: from the writes on its
    // own side, else from those meeting it from the other side.
    let reads_as_day = |b: Bound, starts: bool| {
        day_of(b).is_some_and(|x| {
            all_days_at(x, starts).or_else(|| all_days_at(x, !starts)) == Some(true)
        })
    };
    let from_day = reads_as_day(got.from, true);
    let valid_time = ValidTime {
        from: bound(day_of(got.from), from_day),
        to: bound(day_of(got.to), reads_as_day(got.to, false)),
    };
    let uncertain = from_day && day_of(got.from).is_some_and(|x| d < f64::from(x + 1));
    (valid_time, uncertain)
}
