//! A host's firewall rule, admitting the ports its system admits: how its ports are written, the
//! project's rules, and a rule's creation and patch.

use std::collections::BTreeMap;

use crate::google_cloud::Port;
use google_cloud_compute_v1::model::{self, Firewall};
use google_cloud_gax::paginator::Paginator as _;

use crate::http::{Call, Failure, Refusal};

use super::{Client, called};

/// Returns `ports` as a firewall rule's `allowed` is compared: each `<protocol>:<ports>`,
/// sorted.
pub(super) fn allowed<'a>(ports: impl IntoIterator<Item = &'a Port>) -> Vec<String> {
    let mut allowed: Vec<String> = ports
        .into_iter()
        .map(|port| format!("{}:{}", port.protocol, port.range()))
        .collect();
    allowed.sort();
    allowed.dedup();
    allowed
}

/// Returns the firewall rule that admits `allowed`, each `<protocol>:<ports>`, from
/// `source_ranges` to `target_tags`.
///
/// # Errors
///
/// [`Refusal::Allowed`] for an entry of `allowed` of no protocol.
pub(super) fn rule(
    allowed: &[String],
    source_ranges: &[String],
    target_tags: &[String],
) -> Call<Firewall> {
    let mut by_protocol: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for entry in allowed {
        let (protocol, ports) = entry.split_once(':').ok_or_else(|| {
            Failure::Refused(Refusal::Allowed {
                entry: entry.clone(),
            })
        })?;
        by_protocol.entry(protocol).or_default().push(ports);
    }
    Ok(Firewall::new()
        .set_allowed(by_protocol.into_iter().map(|(protocol, ports)| {
            model::firewall::Allowed::new()
                .set_ip_protocol(protocol)
                .set_ports(ports)
        }))
        .set_source_ranges(source_ranges)
        .set_target_tags(target_tags))
}

impl Client {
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
