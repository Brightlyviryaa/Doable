//! Queries, with values going in and coming out as they did in postgres.js:
//! parameters are text for Postgres to interpret, rows become JSON.

use std::error::Error as StdError;

use chrono::{DateTime, Utc};
use rigo_common::db::Error;
use serde_json::{Map, Value};
use tokio::time::timeout;
use tokio_postgres::{
    Row,
    error::SqlState,
    types::{Format, FromSql, IsNull, Kind, ToSql, Type, private::BytesMut, to_sql_checked},
};
use uuid::Uuid;

use crate::limits::QUERY_TIMEOUT;

/// A parameter. Postgres knows the type from the query.
#[derive(Clone, Debug)]
pub struct Param(Option<String>);

impl From<&str> for Param {
    fn from(text: &str) -> Self {
        Self(Some(text.into()))
    }
}

impl<T: Into<Param>> From<Option<T>> for Param {
    fn from(value: Option<T>) -> Self {
        Self(value.and_then(|value| value.into().0))
    }
}

macro_rules! display {
    ($($kind:ty),*) => {$(
        impl From<$kind> for Param {
            fn from(value: $kind) -> Self {
                Self(Some(value.to_string()))
            }
        }
    )*};
}
display!(String, &String, bool, i32, i64, f64, Uuid);

/// As JSON: `null` is the JSON value, not a missing one.
pub fn json(value: &Value) -> Param {
    Param(Some(value.to_string()))
}

pub fn array<T: AsRef<str>>(items: &[T]) -> Param {
    let quote = |item: &T| format!("\"{}\"", item.as_ref().replace('\\', "\\\\").replace('"', "\\\""));
    Param(Some(format!("{{{}}}", items.iter().map(quote).collect::<Vec<_>>().join(","))))
}

impl ToSql for Param {
    fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn StdError + Sync + Send>> {
        let Some(text) = &self.0 else { return Ok(IsNull::Yes) };
        out.extend_from_slice(text.as_bytes());
        Ok(IsNull::No)
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    to_sql_checked!();
}

/// `params![a, b]`: what a query's `$1`, `$2` stand for.
#[macro_export]
macro_rules! params {
    ($($value:expr),* $(,)?) => { &[$($crate::db::Param::from($value)),*] };
}

/// JavaScript has one kind of number: `1.0` is written `1`.
pub fn plain(value: Value) -> Value {
    match value {
        Value::Number(ref number) => match number.as_f64() {
            Some(float) if number.is_f64() && float.fract() == 0.0 && float.abs() < 9e15 => (float as i64).into(),
            _ => value,
        },
        Value::Array(items) => items.into_iter().map(plain).collect(),
        Value::Object(fields) => fields.into_iter().map(|(name, value)| (name, plain(value))).collect(),
        _ => value,
    }
}

/// Whether a row was refused because there is one like it.
pub fn is_duplicate(error: &Error) -> bool {
    let error = error.downcast_ref::<tokio_postgres::Error>();
    error.and_then(tokio_postgres::Error::code) == Some(&SqlState::UNIQUE_VIOLATION)
}

/// Whether a parameter was not what the query needs, such as an id or a time.
pub fn is_misread(error: &Error) -> bool {
    let error = error.downcast_ref::<tokio_postgres::Error>();
    error.and_then(tokio_postgres::Error::code).is_some_and(|code| code.code().starts_with("22"))
}

/// A time as `Date.toISOString()` writes it.
pub fn iso(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

struct Cell(Value);

impl<'a> FromSql<'a> for Cell {
    fn from_sql(kind: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        let value = match *kind {
            Type::BOOL => bool::from_sql(kind, raw)?.into(),
            Type::INT2 => i16::from_sql(kind, raw)?.into(),
            Type::INT4 => i32::from_sql(kind, raw)?.into(),
            // The shortest form, not the digits of the nearest double.
            Type::FLOAT4 => plain(f32::from_sql(kind, raw)?.to_string().parse::<f64>()?.into()),
            Type::FLOAT8 => plain(f64::from_sql(kind, raw)?.into()),
            Type::UUID => Uuid::from_sql(kind, raw)?.to_string().into(),
            Type::TIMESTAMPTZ => iso(DateTime::from_sql(kind, raw)?).into(),
            Type::JSON | Type::JSONB => plain(Value::from_sql(kind, raw)?),
            Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => String::from_sql(kind, raw)?.into(),
            _ => match kind.kind() {
                Kind::Enum(_) => std::str::from_utf8(raw)?.into(),
                Kind::Array(_) => {
                    let items = Vec::<Option<Self>>::from_sql(kind, raw)?;
                    items.into_iter().map(|item| item.map_or(Value::Null, |Self(value)| value)).collect()
                }
                // int8 and numeric do not fit a number, so their queries must
                // say what they want.
                _ => return Err(format!("cast {kind} in the query").into()),
            },
        };
        Ok(Self(value))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

fn object(row: &Row) -> Result<Value, Error> {
    let mut fields = Map::with_capacity(row.len());
    for (index, column) in row.columns().iter().enumerate() {
        let cell: Option<Cell> = row.try_get(index)?;
        fields.insert(column.name().into(), cell.map_or(Value::Null, |Cell(value)| value));
    }
    Ok(Value::Object(fields))
}

#[derive(Clone)]
pub struct Db {
    pool: deadpool_postgres::Pool,
}

impl Db {
    pub fn new(pool: deadpool_postgres::Pool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &deadpool_postgres::Pool {
        &self.pool
    }

    /// The query is `'static` because each one is kept prepared on every
    /// connection: queries built at runtime would pile up.
    pub async fn all(&self, query: &'static str, params: &[Param]) -> Result<Vec<Value>, Error> {
        let run = async {
            let client = self.pool.get().await?;
            let statement = client.prepare_cached(query).await?;
            let params: Vec<_> = params.iter().map(|param| param as &(dyn ToSql + Sync)).collect();
            client.query(&statement, &params).await?.iter().map(object).collect()
        };
        timeout(QUERY_TIMEOUT, run).await?
    }

    pub async fn one(&self, query: &'static str, params: &[Param]) -> Result<Option<Value>, Error> {
        Ok(self.all(query, params).await?.into_iter().next())
    }

    /// The role of a user in a workspace.
    pub async fn member(&self, workspace: &str, user: Uuid) -> Result<Option<String>, Error> {
        const QUERY: &str = "SELECT role FROM workspace_members WHERE workspace_id = $1 AND user_id = $2";
        let member = self.one(QUERY, params![workspace, user]).await?;
        Ok(member.and_then(|member| member["role"].as_str().map(str::to_owned)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_look_like_those_of_javascript() {
        let value: Value = serde_json::from_str(r#"{"a":1.0,"b":[2.50,-0.0],"c":7}"#).unwrap();
        assert_eq!(plain(value).to_string(), r#"{"a":1,"b":[2.5,0],"c":7}"#);
        assert_eq!(plain(json!(1e300)), json!(1e300));
    }

    #[test]
    fn arrays_quote_their_items() {
        assert_eq!(array(&["a", r#"b"\,"#]).0.unwrap(), r#"{"a","b\"\\,"}"#);
        assert_eq!(array::<&str>(&[]).0.unwrap(), "{}");
    }

    #[test]
    fn missing_is_not_json_null() {
        assert_eq!(Param::from(None::<&str>).0, None);
        assert_eq!(json(&Value::Null).0.as_deref(), Some("null"));
    }
}
