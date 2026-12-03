//! A host's firewall rule: ingress from anywhere to the host's tag, on the ports its system
//! admits.

use google_cloud_compute_v1::model;
use serde::Serialize;

use super::{Found, GoogleCloud, Key};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::firewall::{allowed, rule_of};
use crate::google_cloud::undeclared::Collection;
use crate::http::Call;

/// The firewall rule of a host, `<locket>-<host>`.
#[derive(Debug, Clone, Copy)]
pub struct Firewall;

/// A firewall rule's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallState {
    /// The ports admitted, each `<protocol>:<ports>`, sorted.
    pub allowed: Vec<String>,
    /// The source ranges admitted, sorted.
    pub source_ranges: Vec<String>,
    /// The instance tags the rule applies to, sorted.
    pub target_tags: Vec<String>,
}

impl FirewallState {
    /// Returns the state of `rule` as Compute holds it: a protocol with no ports admits `all`.
    fn of(rule: &model::Firewall) -> FirewallState {
        let entries = rule.allowed.iter().flat_map(|allowed| {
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
        let sorted = |mut values: Vec<String>| {
            values.sort();
            values
        };
        FirewallState {
            allowed: sorted(entries.collect()),
            source_ranges: sorted(rule.source_ranges.clone()),
            target_tags: sorted(rule.target_tags.clone()),
        }
    }

    /// Returns the rule that sets each field.
    fn rule(&self) -> Call<model::Firewall> {
        rule_of(
            Some(self.allowed.clone()),
            Some(self.source_ranges.clone()),
            Some(self.target_tags.clone()),
        )
    }
}

impl Kind for Firewall {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = FirewallState;

    const NAME: &'static str = "firewall";
    const AFTER: &[&'static str] = &["network"];

    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<FirewallState>)>, Refused> {
        Ok(cx
            .file
            .declared(cx.account)?
            .iter()
            .map(|host| {
                let state = FirewallState {
                    allowed: allowed(&host.ports),
                    source_ranges: vec![String::from("0.0.0.0/0")],
                    target_tags: vec![cx.file.locket.named(&host.name)],
                };
                (Key::Marked(host.name.clone()), Known::Now(state))
            })
            .collect())
    }

    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<FirewallState>)]) -> Call<Listing<Self>> {
        let rules = c.project_firewalls().await?;
        c.sorted(rules.into_iter().map(|rule| {
            let name = rule.name.clone().unwrap_or_default();
            Found {
                own: c.locket.host(&name).map(str::to_owned),
                id: name.clone(),
                state: FirewallState::of(&rule),
                location: None,
                description: rule.description.clone(),
                google: name.starts_with("gke-") || name.starts_with("k8s-"),
                name,
            }
        }))
    }

    async fn create(c: &Client<'_, Self>, key: &Key, desired: &FirewallState) -> Call<Held<Self>> {
        let rule = c.insert_firewall(key.host(), desired.rule()?).await?;
        Ok(Held {
            key: key.clone(),
            id: rule.name.clone().unwrap_or_default(),
            state: FirewallState::of(&rule),
        })
    }

    async fn update(
        c: &Client<'_, Self>,
        held: &Held<Self>,
        desired: &FirewallState,
    ) -> Call<Held<Self>> {
        let rule = c.patch_firewall(&held.id, desired.rule()?).await?;
        Ok(Held {
            state: FirewallState::of(&rule),
            ..held.clone()
        })
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        c.remove(Collection::Firewall, None, &held.id).await
    }
}
