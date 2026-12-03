//! A host's firewall rule, admitting the ports its system admits: their declaration, how a rule
//! is written, and how a held one is read.

use std::collections::BTreeMap;
use std::collections::HashMap;

use declaration::google_cloud::Port;
use google_cloud_compute_v1::model::{self, Firewall};
use google_cloud_gax::paginator::Paginator as _;
use serde_json::Value as Json;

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

/// Returns `ports` as a firewall rule's `allowed` is compared: each `<protocol>:<ports>`,
/// sorted.
pub(super) fn allowed<'a>(ports: impl IntoIterator<Item = &'a Port>) -> Vec<String> {
    let mut allowed: Vec<String> = ports
        .into_iter()
        .map(|port| format!("{}:{}", port.protocol(), port.range()))
        .collect();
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
