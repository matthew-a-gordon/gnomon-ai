//! Reading the columns of a row.

use jiff::Timestamp;
use serde_json::{Map, Value};

use tokio_postgres::Row;

use crate::{Bound, Error, Precision};

pub(super) fn object(values: Value) -> Map<String, Value> {
    match values {
        Value::Object(m) => m,
        other => panic!("the Store returned values {other}"),
    }
}

/// A column that holds a time. `timestamptz` holds times outside the range
/// of a `Timestamp`, and `Row::get` panics on a value it cannot convert, so
/// every time is decoded here or in [`optional_time`].
pub(super) fn time(row: &Row, at: usize) -> Result<Timestamp, Error> {
    row.try_get(at).map_err(Error::from_driver)
}

/// A column that holds a time or a null, as [`time`] decodes one.
pub(super) fn optional_time(row: &Row, at: usize) -> Result<Option<Timestamp>, Error> {
    row.try_get(at).map_err(Error::from_driver)
}

/// A Valid-time bound as the Store returns it: unknown, or an instant.
pub(super) fn bound(at: Option<Timestamp>, precision: &str) -> Bound {
    match (Precision::from_sql(precision), at) {
        (None, _) | (_, None) => Bound::Unknown,
        (Some(Precision::Instant), Some(t)) => Bound::At(t),
        (Some(precision), Some(at)) => Bound::Period { at, precision },
    }
}
