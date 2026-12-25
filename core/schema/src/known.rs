//! How a release reads what a later one may have written in JSON: a word that it does not know is as if
//! nobody had said it. Each function is a field's `deserialize_with`.

use std::collections::BTreeMap;
use std::str::FromStr;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// Reads a list without the entries that are not read.
pub(crate) fn list<'de, D, T, C>(source: D) -> Result<C, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
    C: FromIterator<T>,
{
    let entries = Vec::<Value>::deserialize(source)?.into_iter();
    let known = entries.filter_map(|entry| serde_json::from_value(entry).ok());
    Ok(known.collect())
}

/// Reads one thing, or `None` where it is not read.
pub(crate) fn one<'de, D, T>(source: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    Ok(serde_json::from_value(Value::deserialize(source)?).ok())
}

/// Reads a value that is there, which may be null, for a field that is left out where there is none.
pub(crate) fn some<'de, D: Deserializer<'de>>(source: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(source).map(Some)
}

/// Reads a map without the entries whose name is not read. An entry whose name is read must be read whole.
pub(crate) fn named<'de, D, K, V>(source: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: FromStr + Ord,
    V: DeserializeOwned,
{
    let entries = BTreeMap::<String, Value>::deserialize(source)?.into_iter();
    let known = entries.filter_map(|(name, entry)| Some((name.parse().ok()?, entry)));
    known
        .map(|(name, entry)| Ok((name, serde_json::from_value(entry)?)))
        .collect::<serde_json::Result<_>>()
        .map_err(serde::de::Error::custom)
}
