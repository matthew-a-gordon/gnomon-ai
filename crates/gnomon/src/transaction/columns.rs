//! Reading the columns of a row.
//!
//! A decoder reads a row through [`ColumnSource`] and [`Columns`], so a row
//! the Store cannot read, whether a column is missing, of the wrong type, or
//! null where none belongs, fails the call with [`Error::UnexpectedRow`]
//! naming the function and the column. No read through [`Columns`] panics
//! on a row, and every row shape the transaction module reads is read this
//! way: a column constant beside the module's decoder for it. The value of a
//! function that returns one value, such as a new ID, is read with
//! [`scalar`], and a count with [`scalar_count`] or [`Columns::count`],
//! which refuse a negative one.

use std::fmt::Display;

use jiff::Timestamp;
use serde_json::{Map, Value};
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, WasNull, WrongType};

use crate::{Bound, Error, Precision};

/// A row a decoder reads: a [`Row`] from the database, or a `FakeRow` in a
/// unit test. It exists because `Row` has no public constructor, so a
/// decoder that took one could be tested only against Postgres.
pub(crate) trait ColumnSource {
    /// How many columns the row has.
    fn len(&self) -> usize;

    /// Column `idx`, which is below [`len`](Self::len), read by `T`'s own
    /// `FromSql`.
    fn try_get<'a, T: FromSql<'a>>(&'a self, idx: usize) -> Result<T, ColumnError>;
}

/// Why a column that exists could not be read.
#[derive(Debug)]
pub(crate) enum ColumnError {
    /// The column's type is one `T` cannot read. The text names both.
    WrongType(String),
    /// The column is null, and `T` takes no null.
    Null,
    /// `T` refused the value itself, such as a time a [`Timestamp`] cannot
    /// hold. That is a value the database holds, not a row of the wrong
    /// shape, so it stays the error the driver gave.
    Value(Error),
}

impl ColumnSource for Row {
    fn len(&self) -> usize {
        Row::len(self)
    }

    fn try_get<'a, T: FromSql<'a>>(&'a self, idx: usize) -> Result<T, ColumnError> {
        Row::try_get(self, idx).map_err(|e| match std::error::Error::source(&e) {
            Some(cause) if cause.is::<WrongType>() => ColumnError::WrongType(cause.to_string()),
            Some(cause) if cause.is::<WasNull>() => ColumnError::Null,
            _ => ColumnError::Value(Error::from_driver(e)),
        })
    }
}

/// The columns of one row shape in a row: where in the row they start, what
/// the select list calls each one, and the function that returned the row.
/// The names and the function are what an [`Error::UnexpectedRow`] names.
pub(super) struct Columns<'r, R> {
    row: &'r R,
    at: usize,
    names: &'static [&'static str],
    function: &'static str,
}

impl<'r, R: ColumnSource> Columns<'r, R> {
    /// The shape whose columns `names` lists, from column `at` of `row` on,
    /// in a row `function` returned.
    pub(super) fn new(
        row: &'r R,
        at: usize,
        names: &'static [&'static str],
        function: &'static str,
    ) -> Columns<'r, R> {
        Columns {
            row,
            at,
            names,
            function,
        }
    }

    /// The shape's column `i`, read as a `T`.
    pub(super) fn get<T: FromSql<'r>>(&self, i: usize) -> Result<T, Error> {
        if self.at + i >= self.row.len() {
            return Err(self.unexpected(i, "the row has no such column"));
        }
        self.row.try_get(self.at + i).map_err(|e| match e {
            ColumnError::WrongType(why) => self.unexpected(i, why),
            ColumnError::Null => self.unexpected(i, "null, which the column cannot hold"),
            ColumnError::Value(e) => e,
        })
    }

    /// The shape's column `i`, a count, read as a `T` such as an `i64`. A
    /// negative count fails with [`Error::UnexpectedRow`].
    pub(super) fn count<T: FromSql<'r>>(&self, i: usize) -> Result<u64, Error>
    where
        u64: TryFrom<T>,
    {
        u64::try_from(self.get::<T>(i)?)
            .map_err(|_| self.unexpected(i, "a negative number, where a count belongs"))
    }

    /// The shape's column `i`, a name parsed by `T`, such as a Step direction.
    /// A name `T` does not know fails with [`Error::UnexpectedRow`].
    pub(super) fn parse<T: TryFrom<&'r str, Error = Error>>(&self, i: usize) -> Result<T, Error> {
        T::try_from(self.get::<&str>(i)?).map_err(|e| match e {
            Error::UnexpectedRow(why) => self.unexpected(i, why),
            other => other,
        })
    }

    /// The shape's column `i`, an array of UUIDs, each made an ID by `id`.
    pub(super) fn ids<T>(&self, i: usize, id: impl Fn(uuid::Uuid) -> T) -> Result<Vec<T>, Error> {
        Ok(self
            .get::<Vec<uuid::Uuid>>(i)?
            .into_iter()
            .map(id)
            .collect())
    }

    /// The shape's column `i`, a JSON object, as a Node or an Edge Version
    /// holds its values.
    pub(super) fn object(&self, i: usize) -> Result<Map<String, Value>, Error> {
        match self.get::<Value>(i)? {
            Value::Object(values) => Ok(values),
            other => Err(self.unexpected(
                i,
                format!("{}, where a JSON object belongs", json_type(&other)),
            )),
        }
    }

    /// A Valid-time bound from the shape's columns `at`, its time or a
    /// null, and `precision`, the name of its precision.
    pub(super) fn bound(&self, at: usize, precision: usize) -> Result<Bound, Error> {
        let time: Option<Timestamp> = self.get(at)?;
        let name: &str = self.get(precision)?;
        let stated = match name {
            "unknown" => None,
            name => Some(Precision::from_sql(name).ok_or_else(|| {
                self.unexpected(precision, format!("no precision is named {name:?}"))
            })?),
        };
        Ok(match (stated, time) {
            (None, _) | (_, None) => Bound::Unknown,
            (Some(Precision::Instant), Some(t)) => Bound::At(t),
            (Some(precision), Some(at)) => Bound::Period { at, precision },
        })
    }

    /// An [`Error::UnexpectedRow`] about the shape's column `i`.
    pub(super) fn unexpected(&self, i: usize, why: impl Display) -> Error {
        Error::UnexpectedRow(format!(
            "{}, column {}: {why}",
            self.function, self.names[i]
        ))
    }
}

/// The row of a function that returns one. A function replaced by hand may
/// return none, which fails with [`Error::UnexpectedRow`] naming it.
pub(super) fn only_row<'r, R>(rows: &'r [R], function: &'static str) -> Result<&'r R, Error> {
    rows.first()
        .ok_or_else(|| Error::UnexpectedRow(format!("{function}: it returned no row")))
}

/// The value of a function that returns one value, from the rows of
/// `select function(...)`.
pub(super) fn scalar<'r, T: FromSql<'r>, R: ColumnSource>(
    rows: &'r [R],
    function: &'static str,
) -> Result<T, Error> {
    Columns::new(only_row(rows, function)?, 0, &["result"], function).get(0)
}

/// The count a function that returns one returns, from the rows of
/// `select function(...)`, read as a `T` such as an `i32`. A negative count
/// fails with [`Error::UnexpectedRow`].
pub(super) fn scalar_count<'r, T: FromSql<'r>, R: ColumnSource>(
    rows: &'r [R],
    function: &'static str,
) -> Result<u64, Error>
where
    u64: TryFrom<T>,
{
    Columns::new(only_row(rows, function)?, 0, &["result"], function).count::<T>(0)
}

/// What JSON type a value is, without the value, which may be a caller's
/// data.
pub(super) fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "a JSON null",
        Value::Bool(_) => "a JSON boolean",
        Value::Number(_) => "a JSON number",
        Value::String(_) => "a JSON string",
        Value::Array(_) => "a JSON array",
        Value::Object(_) => "a JSON object",
    }
}

/// A row built in a unit test. Each value is held as the bytes its own
/// `ToSql` writes, beside its type, so [`ColumnSource::try_get`] runs the
/// same `FromSql` a [`Row`] from the database runs.
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct FakeRow {
    columns: Vec<(tokio_postgres::types::Type, Option<Vec<u8>>)>,
}

#[cfg(test)]
impl FakeRow {
    /// The row with one more column, of type `ty`, holding `value`.
    pub(crate) fn with(
        mut self,
        value: &(dyn tokio_postgres::types::ToSql + Sync),
        ty: tokio_postgres::types::Type,
    ) -> FakeRow {
        let encoded = encode(value, &ty);
        self.columns.push((ty, encoded));
        self
    }

    /// The row with column `idx` holding `value` of type `ty` in its place.
    pub(crate) fn replaced(
        mut self,
        idx: usize,
        value: &(dyn tokio_postgres::types::ToSql + Sync),
        ty: tokio_postgres::types::Type,
    ) -> FakeRow {
        let encoded = encode(value, &ty);
        self.columns[idx] = (ty, encoded);
        self
    }

    /// The row with one more column, a copy of `other`'s column `idx`.
    pub(crate) fn copied_from(mut self, other: &FakeRow, idx: usize) -> FakeRow {
        self.columns.push(other.columns[idx].clone());
        self
    }

    /// The row with column `idx` of a type no decoder reads.
    pub(crate) fn mistyped(mut self, idx: usize) -> FakeRow {
        self.columns[idx].0 = tokio_postgres::types::Type::POINT;
        self
    }

    /// The row with column `idx` null.
    pub(crate) fn nulled(mut self, idx: usize) -> FakeRow {
        self.columns[idx].1 = None;
        self
    }

    /// The row without its last column.
    pub(crate) fn short(mut self) -> FakeRow {
        self.columns.pop();
        self
    }
}

#[cfg(test)]
fn encode(
    value: &(dyn tokio_postgres::types::ToSql + Sync),
    ty: &tokio_postgres::types::Type,
) -> Option<Vec<u8>> {
    let mut bytes = bytes::BytesMut::new();
    match value
        .to_sql_checked(ty, &mut bytes)
        .expect("a test value encodes as the type it names")
    {
        tokio_postgres::types::IsNull::Yes => None,
        tokio_postgres::types::IsNull::No => Some(bytes.to_vec()),
    }
}

#[cfg(test)]
impl ColumnSource for FakeRow {
    fn len(&self) -> usize {
        self.columns.len()
    }

    fn try_get<'a, T: FromSql<'a>>(&'a self, idx: usize) -> Result<T, ColumnError> {
        let (ty, raw) = &self.columns[idx];
        if !T::accepts(ty) {
            return Err(ColumnError::WrongType(format!(
                "cannot convert between the Rust type `{}` and the Postgres type `{ty}`",
                std::any::type_name::<T>()
            )));
        }
        match T::from_sql_nullable(ty, raw.as_deref()) {
            Ok(value) => Ok(value),
            // A null column, or a null in an array, as `Row` tells it.
            Err(e) if e.is::<WasNull>() => Err(ColumnError::Null),
            Err(e) => panic!("a test value of type {ty} does not decode: {e}"),
        }
    }
}

/// The UUID `n`, for a test value.
#[cfg(test)]
pub(crate) fn id(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128(n)
}

/// The time `text` states, in RFC 3339, for a test value.
#[cfg(test)]
pub(crate) fn at(text: &str) -> Timestamp {
    text.parse().expect("a test time is RFC 3339")
}

/// The message of the [`Error::UnexpectedRow`] `read` must be.
#[cfg(test)]
pub(crate) fn unexpected<T: std::fmt::Debug>(read: Result<T, Error>) -> String {
    match read {
        Err(Error::UnexpectedRow(message)) => message,
        other => panic!("expected an unexpected row, got {other:?}"),
    }
}

/// Fails unless `decode`, which reads `row` as the shape `names` of
/// `function`, refuses the row one column short, each column it reads given
/// another type, and each column that holds no null given one, naming the
/// column each time. `nullable` lists the columns that may be null, where a
/// null must decode, and `unread` those this row's decoding does not read.
#[cfg(test)]
pub(crate) fn assert_refuses<T: std::fmt::Debug>(
    row: &FakeRow,
    function: &str,
    names: &[&str],
    nullable: &[usize],
    unread: &[usize],
    decode: impl Fn(&FakeRow) -> Result<T, Error>,
) {
    assert_eq!(ColumnSource::len(row), names.len());
    decode(row).expect("the well-formed row decodes");
    let about = |i: usize, why: &str| format!("{function}, column {}: {why}", names[i]);
    let last = names.len() - 1;
    if !unread.contains(&last) {
        assert_eq!(
            unexpected(decode(&row.clone().short())),
            about(last, "the row has no such column")
        );
    }
    for i in (0..names.len()).filter(|i| !unread.contains(i)) {
        let message = unexpected(decode(&row.clone().mistyped(i)));
        assert!(
            message.starts_with(&about(i, "cannot convert")),
            "{message}"
        );
        let nulled = decode(&row.clone().nulled(i));
        if nullable.contains(&i) {
            nulled.unwrap_or_else(|e| panic!("a null in column {} decodes: {e}", names[i]));
        } else {
            assert_eq!(
                unexpected(nulled),
                about(i, "null, which the column cannot hold")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio_postgres::types::Type;

    use super::*;

    #[test]
    fn a_function_that_returns_no_row_names_itself() {
        let rows: [FakeRow; 0] = [];

        assert_eq!(
            unexpected(scalar::<i32, _>(&rows, "gnomon.count")),
            "gnomon.count: it returned no row"
        );
    }

    #[test]
    fn a_count_is_a_number_of_zero_or_more() {
        let rows = |n: i32| [FakeRow::default().with(&n, Type::INT4)];

        assert_eq!(scalar_count::<i32, _>(&rows(0), "gnomon.reset").unwrap(), 0);
        assert_eq!(scalar_count::<i32, _>(&rows(3), "gnomon.reset").unwrap(), 3);
        assert_eq!(
            unexpected(scalar_count::<i32, _>(&rows(-1), "gnomon.reset")),
            "gnomon.reset, column result: a negative number, where a count belongs"
        );
        assert_eq!(
            unexpected(scalar_count::<i32, FakeRow>(&[], "gnomon.reset")),
            "gnomon.reset: it returned no row"
        );
    }

    #[test]
    fn a_scalar_is_the_first_column_of_the_row() {
        let rows = [FakeRow::default().with(&7_i32, Type::INT4)];

        assert_eq!(scalar::<i32, _>(&rows, "gnomon.count").unwrap(), 7);
        assert_eq!(
            unexpected(scalar::<i32, _>(
                &[rows[0].clone().nulled(0)],
                "gnomon.count"
            )),
            "gnomon.count, column result: null, which the column cannot hold"
        );
    }
}
