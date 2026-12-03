//! A host's firewall rule, admitting the ports its system admits: their declaration, how a rule
//! is written, and how a held one is read.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use google_cloud_compute_v1::model::{self, Firewall};
use google_cloud_gax::paginator::Paginator as _;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::Error;
use crate::http::{Call, Failure};
use crate::kind::{Info, Step};
use crate::plan::{Fields, Listed};
use crate::resource::Kind as ResourceKind;

use super::undeclared::{Collection, Found, Object};
use super::{Client, Kind, called};

/// What the plan knows of a host's firewall rule.
pub(super) const INFO: Info = Info {
    ..Info::new(Step::Firewall)
};

/// A firewall rule's fields.
pub(super) const ALLOWED: &str = "allowed";
pub(super) const SOURCE_RANGES: &str = "sourceRanges";
pub(super) const TARGET_TAGS: &str = "targetTags";

/// A transport protocol a host serves on.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display, strum::EnumString,
)]
#[strum(serialize_all = "lowercase")]
pub enum Protocol {
    /// TCP.
    Tcp,
    /// UDP.
    Udp,
}

/// A port, or a range of ports, a host serves to the internet on: `<port>[-<port>]/<tcp|udp>`, as
/// `443/tcp` or `60000-61000/udp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Port {
    protocol: Protocol,
    first: u16,
    last: u16,
}

impl Port {
    /// Returns the port `port` of `protocol`.
    #[must_use]
    pub fn new(protocol: Protocol, port: u16) -> Port {
        Port {
            protocol,
            first: port,
            last: port,
        }
    }

    /// Returns its protocol.
    #[must_use]
    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// Returns its ports, first to last.
    #[must_use]
    pub fn ports(&self) -> RangeInclusive<u16> {
        self.first..=self.last
    }

    /// Returns it as a firewall rule's allowed entry is read: `<protocol>:<port>[-<port>]`.
    pub(super) fn allowed(&self) -> String {
        format!("{}:{}", self.protocol, self.range())
    }

    /// Returns its ports as Compute writes them: `<port>` or `<first>-<last>`.
    pub(super) fn range(&self) -> String {
        if self.first == self.last {
            self.first.to_string()
        } else {
            format!("{}-{}", self.first, self.last)
        }
    }
}

impl FromStr for Port {
    type Err = Error;

    /// Reads `<port>[-<port>]/<tcp|udp>`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] for any other text.
    fn from_str(text: &str) -> Result<Port, Error> {
        let refused = || {
            Error::declared(format!(
                "invalid port `{text}`: expected `<port>[-<port>]/<tcp|udp>`, as `443/tcp`"
            ))
        };
        let (ports, protocol) = text.split_once('/').ok_or_else(refused)?;
        let protocol: Protocol = protocol.parse().map_err(|_| refused())?;
        if ports.split('-').any(|port| port.parse() == Ok(0_u16)) {
            return Err(Error::declared(format!(
                "invalid port `{text}`: port 0 is no port a firewall admits"
            )));
        }
        let number = |text: &str| text.parse::<u16>().ok().filter(|port| *port > 0);
        let (first, last) = match ports.split_once('-') {
            Some((first, last)) => (number(first), number(last)),
            None => (number(ports), number(ports)),
        };
        match (first, last) {
            (Some(first), Some(last)) if first <= last => Ok(Port {
                protocol,
                first,
                last,
            }),
            _ => Err(refused()),
        }
    }
}

impl From<Port> for String {
    fn from(port: Port) -> String {
        port.to_string()
    }
}

impl TryFrom<String> for Port {
    type Error = Error;

    fn try_from(text: String) -> Result<Port, Error> {
        text.parse()
    }
}

impl fmt::Display for Port {
    /// Writes `<port>[-<port>]/<protocol>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.range(), self.protocol)
    }
}

/// Returns `ports` as a firewall rule's `allowed` is compared: each `<protocol>:<ports>`,
/// sorted.
pub(super) fn allowed<'a>(ports: impl IntoIterator<Item = &'a Port>) -> Vec<String> {
    let mut allowed: Vec<String> = ports.into_iter().map(Port::allowed).collect();
    allowed.sort();
    allowed.dedup();
    allowed
}

/// Returns the firewall rule that sets `fields`, each of `allowed`, `sourceRanges` and
/// `targetTags` they hold.
pub(super) fn rule(fields: &Fields<Json>) -> Call<Firewall> {
    let strings = |field: &str| -> Call<Option<Vec<String>>> {
        fields
            .get(field)
            .map(|value| {
                serde_json::from_value(value.clone()).map_err(|_| {
                    Failure::Refused(format!("invalid `{field}`: not a list of strings"))
                })
            })
            .transpose()
    };
    rule_of(
        strings(ALLOWED)?,
        strings(SOURCE_RANGES)?,
        strings(TARGET_TAGS)?,
    )
}

/// Returns the firewall rule that sets each of `allowed` (`<protocol>:<ports>` entries),
/// `source_ranges` and `target_tags` that is given.
pub(super) fn rule_of(
    allowed: Option<Vec<String>>,
    source_ranges: Option<Vec<String>>,
    target_tags: Option<Vec<String>>,
) -> Call<Firewall> {
    let mut rule = Firewall::new();
    if let Some(allowed) = allowed {
        let mut by_protocol: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for entry in allowed {
            let (protocol, ports) = entry
                .split_once(':')
                .ok_or_else(|| Failure::Refused(format!("invalid `{ALLOWED}` entry `{entry}`")))?;
            by_protocol
                .entry(protocol.to_owned())
                .or_default()
                .push(ports.to_owned());
        }
        rule = rule.set_allowed(by_protocol.into_iter().map(|(protocol, ports)| {
            model::firewall::Allowed::new()
                .set_ip_protocol(protocol)
                .set_ports(ports)
        }));
    }
    if let Some(ranges) = source_ranges {
        rule = rule.set_source_ranges(ranges);
    }
    if let Some(tags) = target_tags {
        rule = rule.set_target_tags(tags);
    }
    Ok(rule)
}

impl<'a> Client<'a> {
    /// Returns each firewall rule of the project.
    pub(super) async fn project_firewalls(&self) -> Call<Vec<Firewall>> {
        let mut pages = self
            .sdk()
            .await?
            .firewalls
            .list()
            .set_project(&self.project)
            .by_page();
        let mut rules = Vec::new();
        while let Some(page) = pages.next().await {
            rules.extend(called(page)?.items);
        }
        Ok(rules)
    }

    /// Returns each firewall rule of the locket's.
    pub(super) async fn firewalls(&self) -> Call<Found> {
        let mut found = Found::default();
        for held in self.project_firewalls().await? {
            let name = held.name.as_deref().unwrap_or_default();
            let kubernetes = name.starts_with("gke-") || name.starts_with("k8s-");
            let object = Object::new(
                Collection::Firewall,
                None,
                held.name.as_deref(),
                held.description.as_deref(),
                &HashMap::new(),
            )
            .google(kubernetes);
            match self.firewall_listed(held.clone()) {
                Some(listed) => found.listed.push(listed),
                None => self.sort(object, &mut found),
            }
        }
        Ok(found)
    }
}

impl Client<'_> {
    /// Returns the firewall rule as the plan holds it, when it is the locket's.
    pub(super) fn firewall_listed(&self, firewall: Firewall) -> Option<Listed> {
        let host = self.owned(firewall.name.as_deref(), firewall.description.as_deref())?;
        let name = firewall.name.unwrap_or_default();
        let entries = firewall.allowed.iter().flat_map(|allowed| {
            let protocol = allowed.ip_protocol.clone().unwrap_or_default();
            let ports = if allowed.ports.is_empty() {
                vec![String::from("all")]
            } else {
                allowed.ports.clone()
            };
            ports
                .into_iter()
                .map(move |ports| format!("{protocol}:{ports}"))
        });
        let mut entries: Vec<String> = entries.collect();
        entries.sort();
        let sorted = |mut values: Vec<String>| {
            values.sort();
            Json::from(values)
        };
        Some(Listed {
            id: name,
            kind: ResourceKind::GoogleCloud(Kind::Firewall { host }),
            fields: Fields::from([
                (String::from(ALLOWED), Json::from(entries)),
                (String::from(SOURCE_RANGES), sorted(firewall.source_ranges)),
                (String::from(TARGET_TAGS), sorted(firewall.target_tags)),
            ]),
        })
    }
}

impl Client<'_> {
    /// Creates the firewall rule of `host` with `fields`, on the locket's network, and returns
    /// it as held.
    pub(super) async fn create_firewall(&self, host: &str, fields: &Fields<Json>) -> Call<Listed> {
        let held = self.insert_firewall(host, rule(fields)?).await?;
        self.firewall_listed(held)
            .ok_or_else(|| Failure::Unknown(format!("firewall of `{host}` is not the locket's")))
    }

    /// Creates the firewall rule of `host` as `rule`, on the locket's network, and returns it as
    /// held.
    pub(super) async fn insert_firewall(&self, host: &str, rule: Firewall) -> Call<Firewall> {
        let name = &self.locket.named(host);
        let body = rule
            .set_name(name)
            .set_description(self.locket.mark())
            .set_network(format!("global/networks/{}", self.locket.name))
            .set_direction(model::firewall::Direction::Ingress);
        let sdk = self.sdk().await?;
        let insert = sdk
            .firewalls
            .insert()
            .set_project(&self.project)
            .set_body(body);
        self.done(insert.poller()).await?;
        self.get_firewall(name).await
    }

    /// Sets `fields` of the firewall rule `name`, and returns it as held.
    pub(super) async fn update_firewall(&self, name: &str, fields: &Fields<Json>) -> Call<Listed> {
        let held = self.patch_firewall(name, rule(fields)?).await?;
        self.firewall_listed(held)
            .ok_or_else(|| Failure::Unknown(format!("firewall `{name}` is not the locket's")))
    }

    /// Sets the firewall rule `name` to `rule`, and returns it as held.
    pub(super) async fn patch_firewall(&self, name: &str, rule: Firewall) -> Call<Firewall> {
        let sdk = self.sdk().await?;
        let patch = sdk
            .firewalls
            .patch()
            .set_project(&self.project)
            .set_firewall(name)
            .set_body(rule);
        self.done(patch.poller()).await?;
        self.get_firewall(name).await
    }

    /// Returns the firewall rule `name` as held.
    async fn get_firewall(&self, name: &str) -> Call<Firewall> {
        let held = self
            .sdk()
            .await?
            .firewalls
            .get()
            .set_project(&self.project)
            .set_firewall(name)
            .send()
            .await;
        called(held)
    }
}
