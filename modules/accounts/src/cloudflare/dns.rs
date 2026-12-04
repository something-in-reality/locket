//! A zone's DNS records: their declaration, how a held record is read and compared, and the
//! client's calls on them.

use std::borrow::Cow;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use provider::{DomainName, RecordType};
use serde::Deserialize;
use serde_json::Value as Json;

use crate::http::{Call, Failure};
use crate::mark;

use super::Client;

/// A record's fields as a write sends them, by Cloudflare's name.
pub(super) type Fields = std::collections::BTreeMap<String, Json>;

/// The field a record holds its content in.
pub(crate) const CONTENT: &str = "content";

/// The field a record's comment is held in, which marks the record as a locket's.
pub(crate) const COMMENT: &str = "comment";

/// The most characters Cloudflare holds of a record's comment on any plan.
pub(crate) const COMMENT_LENGTH: usize = 100;

/// A record the locket requires, in Cloudflare's fields beside how it is served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    /// The type.
    pub(crate) r#type: RecordType,
    /// The name, in full.
    pub(crate) name: DomainName,
    /// The content.
    pub(crate) content: String,
    /// A mail exchanger's priority.
    pub(crate) priority: Option<u16>,
}

/// Returns the content of a DKIM key record of the Ed25519 public key `public` (RFC 8463).
pub(crate) fn dkim(public: &[u8; 32]) -> String {
    format!("v=DKIM1; k=ed25519; p={}", STANDARD.encode(public))
}

impl Record {
    /// Reads `record` of the data `value`, its type's presentation format, into Cloudflare's
    /// fields: an MX record's `<priority> <exchange>` into its priority and content.
    ///
    /// # Errors
    ///
    /// Why the record is not held: an MX record's value that is not `<priority> <exchange>`, or
    /// a type locket holds no record of, SRV or CAA.
    pub(crate) fn new(record: &provider::Record, value: &str) -> Result<Record, String> {
        let (priority, content) = match record.kind {
            RecordType::A | RecordType::Aaaa | RecordType::Cname | RecordType::Txt => {
                (None, value.to_owned())
            }
            RecordType::Mx => {
                let parsed = (value.split_once(' '))
                    .and_then(|(priority, exchange)| Some((priority.parse().ok()?, exchange)));
                let Some((priority, exchange)) = parsed else {
                    return Err(format!("MX value `{value}` is not `<priority> <exchange>`"));
                };
                (Some(priority), exchange.trim().to_owned())
            }
            RecordType::Srv | RecordType::Caa => {
                return Err(format!("no account holds a record of type {}", record.kind));
            }
        };
        Ok(Record {
            r#type: record.kind,
            name: record.name.clone(),
            content,
            priority,
        })
    }
}

impl fmt::Display for Record {
    /// Writes the record as a zone file line holds it: `<name> <type> [<priority>] <content>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name, self.r#type)?;
        if let Some(priority) = self.priority {
            write!(f, " {priority}")?;
        }
        write!(f, " {}", self.content)
    }
}

/// A DNS record, as Cloudflare holds it, in the members locket reads.
#[derive(Debug, Deserialize)]
pub(super) struct CloudflareRecord {
    pub(super) id: String,
    pub(super) r#type: String,
    pub(super) name: String,
    pub(super) content: String,
    pub(super) ttl: Option<u32>,
    pub(super) proxied: Option<bool>,
    pub(super) priority: Option<u16>,
    pub(super) comment: Option<String>,
}

/// Returns `name` in Punycode, the form Cloudflare holds a name in, lower case; an error when a
/// label is no valid DNS label.
pub(super) fn punycode(name: &str) -> Result<String, idna::Errors> {
    idna::domain_to_ascii_cow(name.as_bytes(), idna::AsciiDenyList::EMPTY).map(Cow::into_owned)
}

/// Returns a name as records are compared: in Punycode, lower case, without a trailing dot.
pub(super) fn normal(name: &str) -> String {
    let name = name.trim_end_matches('.');
    punycode(name).unwrap_or_else(|_| name.to_lowercase())
}

/// Returns `name` as a full name of `zone`: the zone's name for `@`, and a name outside the zone
/// as a label of it.
pub(super) fn qualified(zone: &str, name: &str) -> String {
    let name = normal(name);
    if name == "@" {
        zone.to_owned()
    } else if name == zone || name.ends_with(&format!(".{zone}")) {
        name
    } else {
        format!("{name}.{zone}")
    }
}

/// The types whose content is a host name: Cloudflare's reference describes a CNAME's as a valid
/// hostname, an MX's as a mail server hostname, an NS's as a name server host name and a PTR's
/// as the domain name pointing to the address.
pub(super) const HOSTNAME: [&str; 4] = ["CNAME", "MX", "NS", "PTR"];

/// Returns whether a record of `type` holds a host name as its content.
pub(super) fn hostname(r#type: &str) -> bool {
    HOSTNAME.contains(&r#type)
}

/// Returns a host name as it is compared: as [`normal`] writes a name, the root `.` as itself.
pub(super) fn host(content: &str) -> String {
    if content == "." {
        String::from(content)
    } else {
        normal(content)
    }
}

/// Returns the text of quoted character strings, `"a" "b"` as `ab`, or `None` when `content` is
/// not a sequence of quoted strings.
pub(super) fn unquoted(content: &str) -> Option<String> {
    let mut chars = content.trim().chars().peekable();
    if chars.peek() != Some(&'"') {
        return None;
    }
    let mut text = String::new();
    while chars.peek().is_some() {
        if chars.next() != Some('"') {
            return None;
        }
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => text.push(chars.next()?),
                other => text.push(other),
            }
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
    }
    Some(text)
}

/// Returns a TXT record's text: the concatenation of its quoted strings, or the content itself
/// when it is unquoted.
pub(super) fn text(content: &str) -> String {
    unquoted(content).unwrap_or_else(|| content.to_owned())
}

/// Sets a proxied record's TTL to automatic: Cloudflare controls a proxied record's TTL.
pub(super) fn automatic_when_proxied(body: &mut Json) {
    if body["proxied"] == Json::Bool(true) {
        body["ttl"] = Json::from(1);
    }
}

/// The fields of a held record Cloudflare assigns, which a full overwrite does not carry.
pub(super) const ASSIGNED: [&str; 9] = [
    "id",
    "zone_id",
    "zone_name",
    "created_on",
    "modified_on",
    "proxiable",
    "meta",
    "comment_modified_on",
    "tags_modified_on",
];

/// Returns the body of the full overwrite of the held record `current` with `fields`: every
/// field it holds but those Cloudflare assigns and those held null, so its comment and tags are
/// kept, then each field `fields` holds that is not null. A null comment leaves out a held mark,
/// so the overwrite clears it, and keeps any other comment.
pub(super) fn overwrite(current: Json, fields: &Fields) -> Call<Json> {
    let Json::Object(mut held) = current else {
        return Err(Failure::Unknown(String::from(
            "record read is not an object",
        )));
    };
    held.retain(|field, value| !value.is_null() && !ASSIGNED.contains(&field.as_str()));
    if fields.get(COMMENT).is_some_and(Json::is_null) {
        held.retain(|field, value| {
            field != COMMENT || value.as_str().and_then(mark::marked).is_none()
        });
    }
    let set = fields.iter().filter(|(_, value)| !value.is_null());
    held.extend(set.map(|(field, value)| (field.clone(), value.clone())));
    let mut body = Json::Object(held);
    automatic_when_proxied(&mut body);
    Ok(body)
}

impl Client {
    /// Returns the id of the locket other than the client's whose mark `record`'s comment is;
    /// none for a record the client reads, of no mark or of the client's locket's.
    pub(super) fn owner_of<'r>(&self, record: &'r CloudflareRecord) -> Option<&'r str> {
        let (id, _) = record.comment.as_deref().and_then(mark::marked)?;
        (self.owner.as_deref() != Some(id)).then_some(id)
    }

    /// Returns the records of the zone held as `id`.
    pub(super) async fn read_records(&self, id: &str) -> Call<Vec<CloudflareRecord>> {
        self.list(&format!("zones/{id}/dns_records")).await
    }
}
