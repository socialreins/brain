use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use laravel::db::{Decode, Row};
use uuid::Uuid;

use super::{DbErr, Result};
use crate::models::chrono_of;

/// One row a statement returned.
#[derive(Debug)]
pub struct QueryResult(Row);

impl QueryResult {
    pub(super) fn new(row: Row) -> Self {
        Self(row)
    }

    /// A column by name; the first argument is SeaORM's table prefix and is not used.
    pub fn try_get<T: TryGetable>(&self, _prefix: &str, column: &str) -> Result<T> {
        self.0
            .try_get::<T::Raw>(column)
            .map_err(DbErr::from)
            .and_then(T::convert)
    }

    /// A column by its position.
    pub fn try_get_by_index<T: TryGetable>(&self, index: usize) -> Result<T> {
        self.0
            .try_get::<T::Raw>(index)
            .map_err(DbErr::from)
            .and_then(T::convert)
    }

    /// The columns of the row, in order.
    pub fn column_names(&self) -> Vec<String> {
        self.0
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }
}

/// A type a column reads as: what the driver decodes (`Raw`) and how brain keeps it.
pub trait TryGetable: Sized {
    type Raw: Decode;

    fn convert(raw: Self::Raw) -> Result<Self>;
}

macro_rules! as_decoded {
    ($($type:ty),+ $(,)?) => { $(
        impl TryGetable for $type {
            type Raw = $type;

            fn convert(raw: $type) -> Result<Self> {
                Ok(raw)
            }
        }
    )+ };
}

as_decoded!(
    bool,
    i16,
    i32,
    i64,
    u32,
    u64,
    f32,
    f64,
    String,
    Vec<u8>,
    Uuid,
    serde_json::Value
);

impl TryGetable for DateTime<FixedOffset> {
    type Raw = laravel::time::Timestamp;

    fn convert(raw: Self::Raw) -> Result<Self> {
        Ok(chrono_of(raw))
    }
}

impl TryGetable for DateTime<Utc> {
    type Raw = laravel::time::Timestamp;

    fn convert(raw: Self::Raw) -> Result<Self> {
        Ok(chrono_of(raw).with_timezone(&Utc))
    }
}

impl<T: TryGetable> TryGetable for Option<T> {
    type Raw = Option<T::Raw>;

    fn convert(raw: Self::Raw) -> Result<Self> {
        raw.map(T::convert).transpose()
    }
}

impl TryGetable for NaiveDate {
    type Raw = laravel::time::civil::Date;

    fn convert(raw: Self::Raw) -> Result<Self> {
        NaiveDate::from_ymd_opt(
            i32::from(raw.year()),
            u32::try_from(raw.month()).unwrap_or(1),
            u32::try_from(raw.day()).unwrap_or(1),
        )
        .ok_or_else(|| DbErr::Custom("a date out of range".into()))
    }
}

/// A `text[]` or `jsonb` column of strings; select an array as `to_jsonb(column)`.
impl TryGetable for Vec<String> {
    type Raw = serde_json::Value;

    fn convert(raw: Self::Raw) -> Result<Self> {
        serde_json::from_value(raw).map_err(|e| DbErr::Custom(e.to_string()))
    }
}
