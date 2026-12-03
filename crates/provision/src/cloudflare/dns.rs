//! A zone's DNS records: their declaration, how a held record is read and compared, and the
//! client's calls on them.

use std::borrow::Cow;
use std::ops::RangeInclusive;

use declaration::dns::Type;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::http::{self, Call, Failure};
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

/// The record types Cloudflare proxies.
pub(super) const PROXIABLE: [Type; 3] = [Type::A, Type::Aaaa, Type::Cname];

/// The widest range of TTLs in seconds a record takes besides 1, Cloudflare's automatic: 30 to
/// 86400 on an Enterprise zone, from 60 on any other, whose plan locket does not read.
pub(super) const TTL: RangeInclusive<i64> = 30..=86_400;

/// The priorities a record takes.
pub(super) const PRIORITY: RangeInclusive<i64> = 0..=65_535;

/// A record, in Cloudflare's fields.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Record {
    /// The type.
    pub(crate) r#type: Type,
    /// The name, in full, lower case, without a trailing dot; its labels may be Unicode.
    pub(crate) name: String,
    /// The content.
    pub(crate) content: String,
    /// The time to live in seconds, as written; 1 is Cloudflare's automatic.
    pub(super) ttl: Option<i64>,
    /// Whether Cloudflare proxies the name.
    pub(super) proxied: Option<bool>,
    /// A mail exchanger's priority, as written.
    pub(super) priority: Option<i64>,
}

impl Record {
    /// Returns the record `stated` states at `name`, holding `content`.
    pub(crate) fn stated(
        stated: &declaration::dns::Record,
        name: &declaration::dns::Domain,
        content: String,
    ) -> Record {
        Record {
            ttl: stated.ttl,
            proxied: stated.proxied,
            ..Record::derived(stated.r#type, name, content, stated.priority)
        }
    }

    /// Returns the record a host derives: `type` at `name` holding `content`, with `priority`,
    /// an automatic TTL, unproxied.
    pub(crate) fn derived(
        r#type: Type,
        name: &declaration::dns::Domain,
        content: String,
        priority: Option<u16>,
    ) -> Record {
        Record {
            r#type,
            name: name.to_string(),
            content,
            ttl: None,
            proxied: None,
            priority: priority.map(i64::from),
        }
    }

    /// Returns why the record, declared in the zone `zone`, is invalid: its name is not lower
    /// case without a trailing dot and in the zone, `proxied = true` is not of a type Cloudflare
    /// proxies or has a TTL other than 1, or a TTL or a priority is out of the range Cloudflare
    /// takes.
    pub(crate) fn validate(&self, zone: &str) -> Result<(), String> {
        let Record {
            r#type,
            name,
            ttl,
            proxied,
            priority,
            ..
        } = self;
        if *name != name.trim_end_matches('.').to_lowercase() {
            return Err(format!(
                "invalid `name` `{name}`: must be lower case without a trailing dot"
            ));
        }
        let held = punycode(name)
            .map_err(|_| format!("invalid `name` `{name}`: must be valid DNS labels"))?;
        if held != zone && !held.ends_with(&format!(".{zone}")) {
            return Err(format!("invalid `name` `{name}`: must be in zone `{zone}`"));
        }
        if *proxied == Some(true) && !PROXIABLE.contains(r#type) {
            return Err(format!(
                "invalid `proxied` of {} record `{name}`: only A, AAAA and CNAME records are proxied",
                r#type
            ));
        }
        if let (Some(true), Some(ttl)) = (proxied, ttl.filter(|ttl| *ttl != 1)) {
            return Err(format!(
                "invalid `ttl` `{ttl}` of proxied record `{name}`: must be 1, Cloudflare's \
                 automatic"
            ));
        }
        if let Some(ttl) = ttl.filter(|ttl| *ttl != 1 && !TTL.contains(ttl)) {
            return Err(format!(
                "invalid `ttl` `{ttl}` of record `{name}`: must be 1 or 60 to 86400 (30 to 86400 on \
                 an Enterprise zone)"
            ));
        }
        if let Some(priority) = priority.filter(|priority| !PRIORITY.contains(priority)) {
            return Err(format!(
                "invalid `priority` `{priority}` of record `{name}`: must be 0 to 65535"
            ));
        }
        Ok(())
    }
}

/// A DNS record, as Cloudflare holds it, in the members locket reads. A record's `data`, which
/// holds the value of a CAA, SRV or HTTPS record, is not ignored and is named unread.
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

impl http::Answer for CloudflareRecord {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "tags", "meta", "settings", "private_routing", "proxiable", "created_on",
        "modified_on", "comment_modified_on", "tags_modified_on", "zone_id", "zone_name",
    ];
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
    /// Returns whether the client reads `record`: no comment marks it, or the client's locket
    /// does.
    pub(super) fn reads(&self, record: &CloudflareRecord) -> bool {
        match record.comment.as_deref().and_then(mark::marked) {
            Some((id, _)) => self.owner.as_deref() == Some(id),
            None => true,
        }
    }

    /// Returns the records of the zone, held as `id`, that the client reads, with the paths of
    /// the members locket does not read.
    pub(super) async fn read_records(
        &self,
        id: &str,
    ) -> Call<(Vec<CloudflareRecord>, http::Unseen)> {
        let (records, unseen): (Vec<CloudflareRecord>, _) =
            self.list(&format!("zones/{id}/dns_records")).await?;
        let read = records
            .into_iter()
            .filter(|record| self.reads(record))
            .collect();
        Ok((read, unseen))
    }
}
