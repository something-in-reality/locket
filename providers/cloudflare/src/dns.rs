//! The DNS records of a zone, as sets of one name and type: the unit in which one is wanted, found and
//! owned.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};

use controller::{Found, Resources};
use locket::schema::dns::Kind;
use locket::schema::identity::{Id, Locket};
use locket::schema::{Error, Result};
use provider::is_owner;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::State;

/// What is wanted of the records of one name and type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Set {
    pub(crate) name: String,
    pub(crate) kind: Kind,
    pub(crate) values: BTreeSet<String>,
    /// The comment of each record, which marks it as the locket's.
    pub(crate) mark: String,
}

impl Set {
    /// Returns the record of the set with `value`. A TTL of 1 is automatic.
    pub(crate) fn record(&self, value: &str) -> Value {
        let mut record = json!({
            "type": self.kind.as_str(), "name": self.name, "content": value,
            "ttl": 1, "proxied": false, "comment": self.mark,
        });
        if let (Kind::Mx, Some((preference, host))) = (self.kind, value.split_once(' ')) {
            record["content"] = json!(host);
            record["priority"] = json!(preference.parse::<u16>().unwrap_or_default());
        }
        record
    }
}

pub(crate) fn resource(name: &str, kind: &str) -> String {
    format!("record {name} {kind}")
}

/// Returns the name of the resource that is someone else's texts at the name of the set `resource`.
pub(crate) fn other(resource: &str) -> String {
    format!("other {resource}")
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Stored {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    name: String,
    #[serde(default)]
    content: String,
    priority: Option<u16>,
    comment: Option<String>,
}

/// Returns the sets that `records` form. A set is the locket's if each of its records has the mark. The
/// texts of a name have nothing to do with each other, so someone else's are a set of their own
/// ([`other`]).
pub(crate) fn found(records: Vec<Stored>, locket: &Id<Locket>) -> Resources<State> {
    let mut sets: BTreeMap<String, Found<State>> = BTreeMap::new();
    for record in records {
        let Ok(kind) = record.kind.parse::<Kind>() else {
            continue;
        };
        let content = match record.priority {
            Some(priority) if kind == Kind::Mx => format!("{priority} {}", record.content),
            _ => record.content,
        };
        let value = value(kind, &content).unwrap_or(content);
        let ours = record
            .comment
            .is_some_and(|comment| is_owner(&comment, locket));
        let none = Found::ours(State::Records {
            values: Vec::new(),
            ids: Vec::new(),
        });
        let mut name = resource(&host(&record.name), &record.kind);
        if kind == Kind::Txt && !ours {
            name = other(&name);
        }
        let set = sets.entry(name).or_insert(none);
        if let State::Records { values, ids } = &mut set.state {
            values.push(value);
            ids.push(record.id);
        }
        if !ours {
            set.whose = controller::Whose::Theirs;
        }
    }
    sets
}

/// Returns `data`, of a record of type `kind`, in the form in which values are compared, whatever
/// Cloudflare or a module writes.
pub(crate) fn value(kind: Kind, data: &str) -> Result<String> {
    let trimmed = data.trim();
    let value = match kind {
        Kind::A => trimmed
            .parse()
            .ok()
            .map(|address: Ipv4Addr| address.to_string()),
        Kind::Aaaa => trimmed
            .parse()
            .ok()
            .map(|address: Ipv6Addr| address.to_string()),
        Kind::Cname => (!trimmed.contains(' ')).then(|| host(trimmed)),
        Kind::Mx => trimmed.split_once(' ').and_then(|(preference, exchange)| {
            let preference: u16 = preference.parse().ok()?;
            Some(format!("{preference} {}", host(exchange.trim())))
        }),
        Kind::Txt => Some(unquoted(trimmed).unwrap_or_else(|| data.to_owned())),
    };
    value.ok_or_else(|| Error::Reject(format!("invalid {kind} record data `{data}`")))
}

fn host(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// Returns the text of the quoted strings that `text` consists of, `"a" "b"` as `ab`, or `None` if it does
/// not.
fn unquoted(text: &str) -> Option<String> {
    let mut chars = text.chars().peekable();
    let mut joined = String::new();
    chars.peek()?;
    while let Some(quote) = chars.next() {
        if quote != '"' {
            return None;
        }
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => joined.push(chars.next()?),
                other => joined.push(other),
            }
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
    }
    Some(joined)
}

#[cfg(test)]
mod tests {
    use locket::schema::test;

    use super::*;

    #[test]
    fn a_value_is_compared_whatever_its_notation() {
        let same = [
            (Kind::Aaaa, "2001:DB8:0::7", "2001:db8::7"),
            (Kind::Cname, "Mail.Example.org.", "mail.example.org"),
            (Kind::Mx, "10  Mail.example.org.", "10 mail.example.org"),
            (Kind::Txt, r#""v=spf1 " "-all""#, "v=spf1 -all"),
            (Kind::Txt, "v=spf1 -all", "v=spf1 -all"),
        ];
        for (kind, written, expected) in same {
            assert_eq!(value(kind, written).as_deref(), Ok(expected));
        }
    }

    #[test]
    fn data_that_is_not_of_its_type_is_refused() {
        let refused = [
            (Kind::A, "192.0.2"),
            (Kind::Aaaa, "192.0.2.1"),
            (Kind::Mx, "mail"),
        ];
        for (kind, data) in refused {
            assert!(
                matches!(value(kind, data), Err(Error::Reject(_))),
                "{kind} {data}"
            );
        }
    }

    /// Cloudflare stores the preference of an MX record as a field of its own.
    #[test]
    fn a_mail_exchange_is_found_as_it_was_written() {
        let locket = test::root(0).child(&test::LOCKET).id();
        let value = "10 mail.example.org".to_owned();
        let set = Set {
            name: "example.org".to_owned(),
            kind: Kind::Mx,
            values: [value.clone()].into(),
            mark: provider::owner(&locket),
        };
        let mut record = set.record(&value);
        record["id"] = json!("r1");
        let stored = serde_json::from_value(record).expect("a stored record");
        let state = State::Records {
            values: vec![value],
            ids: vec!["r1".to_owned()],
        };
        let expected = [(resource("example.org", "MX"), Found::ours(state))].into();
        assert_eq!(found(vec![stored], &locket), expected);
    }
}
