use std::borrow::Cow;

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Utc};
use regex::{Captures, Regex};
use uuid::Uuid;

use super::{DbErr, Result, Statement};
use crate::models::timestamp_of;

/// A value bound to a placeholder. `None` is a NULL of the type, as Postgres wants it typed.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(Option<bool>),
    SmallInt(Option<i16>),
    Int(Option<i32>),
    BigInt(Option<i64>),
    Double(Option<f64>),
    String(Option<String>),
    Bytes(Option<Vec<u8>>),
    Uuid(Option<Uuid>),
    Time(Option<DateTime<Utc>>),
    Json(Option<serde_json::Value>),
    Date(Option<NaiveDate>),
    /// Sent as one JSON array; see the module docs.
    UuidArray(Option<Vec<Uuid>>),
    /// Sent as one JSON array; see the module docs.
    TextArray(Option<Vec<String>>),
    /// Sent as one JSON array; see the module docs.
    IntArray(Option<Vec<i32>>),
}

macro_rules! from_value {
    ($($type:ty => $variant:ident),+ $(,)?) => { $(
        impl From<$type> for Value {
            fn from(v: $type) -> Self {
                Self::$variant(Some(v))
            }
        }

        impl From<Option<$type>> for Value {
            fn from(v: Option<$type>) -> Self {
                Self::$variant(v)
            }
        }
    )+ };
}

from_value!(
    bool => Bool,
    i16 => SmallInt,
    i32 => Int,
    i64 => BigInt,
    f64 => Double,
    String => String,
    Vec<u8> => Bytes,
    Uuid => Uuid,
    DateTime<Utc> => Time,
    serde_json::Value => Json,
    NaiveDate => Date,
    Vec<Uuid> => UuidArray,
    Vec<String> => TextArray,
    Vec<i32> => IntArray,
);

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::String(Some(v.to_owned()))
    }
}

impl From<Option<&str>> for Value {
    fn from(v: Option<&str>) -> Self {
        Self::String(v.map(str::to_owned))
    }
}

impl From<&String> for Value {
    fn from(v: &String) -> Self {
        Self::String(Some(v.clone()))
    }
}

impl From<u32> for Value {
    fn from(v: u32) -> Self {
        Self::BigInt(Some(i64::from(v)))
    }
}

impl From<u64> for Value {
    fn from(v: u64) -> Self {
        Self::BigInt(Some(i64::try_from(v).unwrap_or(i64::MAX)))
    }
}

impl From<usize> for Value {
    fn from(v: usize) -> Self {
        Self::BigInt(Some(i64::try_from(v).unwrap_or(i64::MAX)))
    }
}

impl From<Option<u32>> for Value {
    fn from(v: Option<u32>) -> Self {
        Self::BigInt(v.map(i64::from))
    }
}

impl From<DateTime<FixedOffset>> for Value {
    fn from(v: DateTime<FixedOffset>) -> Self {
        Self::Time(Some(v.with_timezone(&Utc)))
    }
}

impl From<Option<DateTime<FixedOffset>>> for Value {
    fn from(v: Option<DateTime<FixedOffset>>) -> Self {
        Self::Time(v.map(|t| t.with_timezone(&Utc)))
    }
}

impl From<&[Uuid]> for Value {
    fn from(v: &[Uuid]) -> Self {
        Self::UuidArray(Some(v.to_vec()))
    }
}

impl From<&[String]> for Value {
    fn from(v: &[String]) -> Self {
        Self::TextArray(Some(v.to_vec()))
    }
}

/// Postgres keeps no NUL character in text or `jsonb`: a query that binds one fails. Somebody
/// else's comment may hold one, and a round that stores it would fail again each time it reads
/// it, so it is left out here, for every query.
fn without_nul(mut text: String) -> String {
    text.retain(|c| c != '\0');
    text
}

/// `without_nul` of every string and key in `v`.
fn json_without_nul(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        J::String(s) => J::String(without_nul(s)),
        J::Array(list) => J::Array(list.into_iter().map(json_without_nul).collect()),
        J::Object(map) => J::Object(
            map.into_iter()
                .map(|(k, v)| (without_nul(k), json_without_nul(v)))
                .collect(),
        ),
        v => v,
    }
}

impl Value {
    /// What the driver binds, and the SQL type of an array (the elements are read back as it).
    fn bound(self) -> (laravel::db::Value<'static>, Option<&'static str>) {
        use laravel::db::Value as L;
        match self {
            Self::Bool(v) => (L::Boolean(v), None),
            Self::SmallInt(v) => (L::SmallInteger(v), None),
            Self::Int(v) => (L::Integer(v), None),
            Self::BigInt(v) => (L::BigInteger(v), None),
            Self::Double(v) => (L::Double(v), None),
            Self::String(v) => (L::Text(v.map(without_nul).map(Cow::Owned)), None),
            Self::Bytes(v) => (L::Binary(v.map(Cow::Owned)), None),
            Self::Uuid(v) => (L::Uuid(v), None),
            Self::Time(v) => (L::Timestamp(v.map(timestamp_of)), None),
            Self::Json(v) => (v.map(json_without_nul).map_or(L::Json(None), L::json), None),
            Self::Date(v) => (
                L::Date(v.and_then(|d| {
                    laravel::time::civil::Date::new(
                        i16::try_from(d.year()).ok()?,
                        i8::try_from(d.month()).ok()?,
                        i8::try_from(d.day()).ok()?,
                    )
                    .ok()
                })),
                None,
            ),
            Self::UuidArray(v) => (v.map_or(L::Json(None), L::json), Some("uuid")),
            Self::TextArray(v) => (
                v.map(|l| l.into_iter().map(without_nul).collect::<Vec<_>>())
                    .map_or(L::Json(None), L::json),
                Some("text"),
            ),
            Self::IntArray(v) => (v.map_or(L::Json(None), L::json), Some("int")),
        }
    }
}

/// The SQL and the values the driver takes: an array's placeholder reads the JSON array back.
pub(super) fn prepare(stmt: Statement) -> Result<(String, Vec<laravel::db::Value<'static>>)> {
    let Statement { mut sql, values } = stmt;
    let mut bound = Vec::with_capacity(values.len());
    for (i, value) in values.into_iter().enumerate() {
        let (value, array) = value.bound();
        if let Some(element) = array {
            sql = expand(&sql, i + 1, element)?;
        }
        bound.push(value);
    }
    Ok((sql, bound))
}

/// `$n` read as an array of `element`s from the JSON bound to it. A cast after it (`::uuid[]`)
/// stays, and casts the array to what it already is.
fn expand(sql: &str, n: usize, element: &str) -> Result<String> {
    // The character after `$n` is matched so that `$1` is not the start of `$10`.
    let placeholder =
        Regex::new(&format!(r"\${n}(\D|$)")).map_err(|e| DbErr::Custom(e.to_string()))?;
    let read = format!(
        "(CASE WHEN ${n}::jsonb IS NULL THEN NULL \
         ELSE ARRAY(SELECT jsonb_array_elements_text(${n}::jsonb)::{element}) END)"
    );
    Ok(placeholder
        .replace_all(sql, |found: &Captures| format!("{read}{}", &found[1]))
        .into_owned())
}
