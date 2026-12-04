//! A zone's DNS records.
//!
//! A record is keyed by its type and name where the declaration states one record of its type at
//! its name, a CNAME always, and otherwise by its type, name and content. A held record is listed
//! by its content and takes the declared key at the plan ([`Kind::matched`](crate::engine::Kind::matched)): a changed content
//! or mark of the one record is an update of it. The records the declaration requires are
//! [`required`](super::required)'s. A record's state is its content, TTL, proxying, priority and
//! the mark in its comment, normalised as it is parsed: a name in Punycode, lower case, without a
//! trailing dot, a host name or an address as it is compared, and TXT content as its text
//! whatever its quoting.

use std::fmt;
use std::net::Ipv6Addr;

use reqwest::Method;
use serde::Serialize;
use serde_json::{Value as Json, json};

use std::collections::BTreeMap;

use super::required::{required, unsent};
use crate::engine::{Context, Held, Known, Listing, Refused};
use crate::http::Call;
use crate::mark;

use super::super::dns::{
    CloudflareRecord, Fields, automatic_when_proxied, host, hostname, overwrite, qualified, text,
};
use super::super::{CONTENT, Client, Record};
use super::Cloudflare;

/// A record of a zone.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Kind;

/// What tells a record from its siblings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    /// The one record of its type at its name, whatever its content.
    One {
        /// The type, as `CNAME`.
        r#type: String,
        /// The name, in full, in Punycode, lower case, without a trailing dot.
        name: String,
    },
    /// The record of its type, name and content.
    Each {
        /// The type, as `TXT`.
        r#type: String,
        /// The name.
        name: String,
        /// The content, as [`content`] normalises it.
        content: String,
    },
}

impl Key {
    /// Returns the key of a record of `type` at `name` holding `content`, the one record of its
    /// type at its name where `one` holds.
    fn of(r#type: &str, name: &str, content: &str, one: bool) -> Key {
        if one {
            Key::One {
                r#type: r#type.to_owned(),
                name: name.to_owned(),
            }
        } else {
            Key::Each {
                r#type: r#type.to_owned(),
                name: name.to_owned(),
                content: content.to_owned(),
            }
        }
    }

    fn name(&self) -> &str {
        match self {
            Key::One { name, .. } | Key::Each { name, .. } => name,
        }
    }

    fn r#type(&self) -> &str {
        match self {
            Key::One { r#type, .. } | Key::Each { r#type, .. } => r#type,
        }
    }
}

impl fmt::Display for Key {
    /// Writes `<type>/<name>`, then ` <content>` where the key holds it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.r#type(), self.name())?;
        if let Key::Each { content, .. } = self {
            write!(f, " {content}")?;
        }
        Ok(())
    }
}

/// A record's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct State {
    /// The content, as [`content`] normalises it.
    pub(crate) content: String,
    /// The time to live in seconds; 1 is Cloudflare's automatic.
    pub(crate) ttl: u32,
    /// Whether Cloudflare proxies the name.
    pub(crate) proxied: bool,
    /// A mail exchanger's priority.
    pub(crate) priority: Option<u16>,
    /// The mark, `None` where the comment is none or is not a mark.
    pub(crate) comment: Option<String>,
}

/// Returns `raw`, the content of a record of `type`, as records are compared: a host name in
/// Punycode, lower case, without a trailing dot; a TXT record as its text; an AAAA record as
/// its address in canonical notation; any other content as written.
#[must_use]
pub(crate) fn content(r#type: &str, raw: &str) -> String {
    match r#type {
        r#type if hostname(r#type) => host(raw),
        "TXT" => text(raw),
        "AAAA" => raw
            .parse::<Ipv6Addr>()
            .map_or_else(|_| raw.to_owned(), |address| address.to_string()),
        _ => raw.to_owned(),
    }
}

impl State {
    /// Returns the fields of the record `held` as Cloudflare holds it.
    fn held(held: &CloudflareRecord) -> State {
        State {
            content: content(&held.r#type, &held.content),
            ttl: held.ttl.unwrap_or(1),
            proxied: held.proxied.unwrap_or(false),
            priority: held.priority,
            comment: held
                .comment
                .clone()
                .filter(|comment| mark::marked(comment).is_some()),
        }
    }

    /// Returns the fields of the record `record`, marked `mark`.
    pub(super) fn stated(record: &Record, mark: Option<String>) -> State {
        State {
            content: content(&record.r#type.to_string(), &record.content),
            ttl: 1,
            proxied: false,
            priority: record.priority,
            comment: mark,
        }
    }

    /// Returns the fields as a write sends them: a null comment clears a held mark.
    fn fields(&self) -> Fields {
        Fields::from([
            (String::from(CONTENT), Json::from(self.content.clone())),
            (String::from("ttl"), Json::from(self.ttl)),
            (String::from("proxied"), Json::from(self.proxied)),
            (String::from("priority"), Json::from(self.priority)),
            (String::from("comment"), Json::from(self.comment.clone())),
        ])
    }
}

/// Returns `held` as Cloudflare answers it, in the zone `zone`, keyed `key`, or by its content.
fn held_record(zone: &str, held: &CloudflareRecord, key: Option<&Key>) -> Held<Kind> {
    let state = State::held(held);
    let name = qualified(zone, &held.name);
    Held {
        key: key
            .cloned()
            .unwrap_or_else(|| Key::of(&held.r#type, &name, &state.content, false)),
        id: held.id.clone(),
        state,
    }
}

/// Returns whether `a` and `b` are records of one type at one name.
fn sited(a: &Key, b: &Key) -> bool {
    a.r#type() == b.r#type() && a.name() == b.name()
}

impl crate::engine::Kind for Kind {
    type Provider = Cloudflare;
    type Key = Key;
    type State = State;

    const NAME: &'static str = "dns_record";

    /// The records [`required`] of the zone, each the one of its type at its name where the
    /// zone requires one, as it requires one CNAME of a name at most.
    fn desired(cx: &Context<'_, Cloudflare>) -> Result<Vec<(Key, Known<State>)>, Refused> {
        let Some(file) = cx.file.zone(cx.account).map_err(Refused::new)? else {
            return Ok(Vec::new());
        };
        let required: Vec<_> = required(cx)
            .map_err(Refused::new)?
            .into_iter()
            .filter(|claim| claim.zone == cx.account)
            .collect();
        let mut sites: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for claim in &required {
            *sites.entry((&claim.r#type, &claim.name)).or_default() += 1;
        }
        Ok(required
            .iter()
            .map(|claim| {
                let one = sites[&(&*claim.r#type, &*claim.name)] == 1;
                let content = match &claim.state {
                    Known::Now(state) => state.content.as_str(),
                    Known::After(_) => "",
                };
                let key = Key::of(&claim.r#type, &claim.name, content, one);
                let state = match &claim.state {
                    Known::Now(state) => {
                        let (ttl, proxied) = file.serving(&claim.r#type, &claim.name);
                        Known::Now(State {
                            ttl,
                            proxied,
                            ..state.clone()
                        })
                    }
                    Known::After(at) => Known::After(at.clone()),
                };
                (key, state)
            })
            .collect())
    }

    /// Notes each domain that sends mail no Resend account lists, and each serving of the
    /// zone's file that names no record the zone holds for the locket.
    fn notes(cx: &Context<'_, Cloudflare>) -> Vec<String> {
        let (Ok(required), Ok(Some(file))) = (required(cx), cx.file.zone(cx.account)) else {
            return Vec::new();
        };
        let mut notes = unsent(cx, &required);
        notes.extend(
            file.served()
                .filter(|(r#type, name)| {
                    !(required.iter()).any(|claim| {
                        claim.zone == cx.account && claim.r#type == *r#type && claim.name == *name
                    })
                })
                .map(|(r#type, name)| {
                    format!("`[records.\"{name}\".{type}]` names no record the locket requires")
                }),
        );
        notes
    }

    /// Lists the records the zone's client reads, each by its content, and another locket's
    /// records, each at the key of the one record of its type at its name and at its content's.
    async fn list(
        c: &crate::engine::Client<'_, Self>,
        _: &[(Key, Known<State>)],
    ) -> Call<Listing<Kind>> {
        let Some((client, _)) = c.zone() else {
            return Ok(Listing::default());
        };
        let id = client.zone_id().await?;
        let mut listing = Listing::default();
        for record in client.read_records(id).await? {
            let held = held_record(&client.zone, &record, None);
            match client.owner_of(&record) {
                None => listing.held.push(held),
                Some(owner) => {
                    let one = Key::of(held.key.r#type(), held.key.name(), "", true);
                    listing.foreign.push((one, owner.to_owned()));
                    listing.foreign.push((held.key, owner.to_owned()));
                }
            }
        }
        Ok(listing)
    }

    /// Of the records of a type at a name the zone declares one of, keys the one holding the
    /// declared content, or else the first, as that one; any other stays keyed by its content.
    fn matched(held: &mut [Held<Kind>], declared: &[(Key, Known<State>)]) {
        for (key, known) in declared {
            if !matches!(key, Key::One { .. }) || held.iter().any(|held| held.key == *key) {
                continue;
            }
            let at = |held: &Held<Kind>| sited(&held.key, key);
            let content = match known {
                Known::Now(state) => Some(&state.content),
                Known::After(_) => None,
            };
            let one = (held.iter())
                .position(|held| at(held) && Some(&held.state.content) == content)
                .or_else(|| held.iter().position(at));
            if let Some(one) = one {
                held[one].key = key.clone();
            }
        }
    }

    /// Creates the record `key` as `desired`. A proxied record's TTL is automatic.
    async fn create(
        c: &crate::engine::Client<'_, Self>,
        key: &Key,
        desired: &State,
    ) -> Call<Held<Kind>> {
        let client = c.client()?;
        let id = client.zone_id().await?;
        let mut body = json!({ "type": key.r#type(), "name": key.name() });
        for (field, value) in desired
            .fields()
            .iter()
            .filter(|(_, value)| !value.is_null())
        {
            body[field.as_str()] = value.clone();
        }
        automatic_when_proxied(&mut body);
        let request = client.request(Method::POST, &format!("zones/{id}/dns_records"));
        let created: CloudflareRecord = Client::send(request.json(&body)).await?;
        Ok(held_record(&client.zone, &created, Some(key)))
    }

    /// Overwrites `held` whole: read, `desired` laid over it, written back, so its comment and
    /// tags are kept.
    async fn update(
        c: &crate::engine::Client<'_, Self>,
        held: &Held<Kind>,
        desired: &State,
    ) -> Call<Held<Kind>> {
        let client = c.client()?;
        let zone = client.zone_id().await?;
        let path = format!("zones/{zone}/dns_records/{}", held.id);
        let current: Json = Client::send(client.request(Method::GET, &path)).await?;
        let body = overwrite(current, &desired.fields())?;
        let request = client.request(Method::PUT, &path).json(&body);
        let updated: CloudflareRecord = Client::send(request).await?;
        Ok(held_record(&client.zone, &updated, Some(&held.key)))
    }

    async fn delete(c: &crate::engine::Client<'_, Self>, held: &Held<Kind>) -> Call<()> {
        let client = c.client()?;
        let zone = client.zone_id().await?;
        let path = format!("zones/{zone}/dns_records/{}", held.id);
        let _: Json = Client::send(client.request(Method::DELETE, &path)).await?;
        Ok(())
    }
}
