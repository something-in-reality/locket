//! [`Provision`]: the record of one change at a provider, and [`Provisions`], the fold of its topic,
//! which is what the cluster owns at each provider.

use std::collections::BTreeMap;
use std::fmt;

use identity::{EndpointId, Format};
use log::{Offset, Payload, Record};
use serde::{Deserialize, Serialize};

use crate::{cloudflare, github, google, resend};

/// One change at a provider. A `belmont` process the cluster's key signed appends it before it
/// asks the provider, with no outcome, and again with the outcome.
///
/// # Examples
///
/// ```
/// use identity::Format as _;
/// use provision::{Action, Kind, Outcome, Provision, Resource, google};
///
/// let resource = Resource {
///     account: "012".into(),
///     kind: Kind::Google(google::Kind::Firewall { name: "belmont-012-cloud".into() }),
/// };
/// let done = Provision {
///     resource,
///     action: Action::Create,
///     outcome: Some(Outcome::Done("4471870239915082631".into())),
/// };
/// assert_eq!(done.to_string(), "google/012/firewall/belmont-012-cloud create 4471870239915082631");
/// assert_eq!(Provision::decode(&done.encode())?, done);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provision {
    /// The resource the change is made to.
    pub resource: Resource,
    /// What the provider is asked to do.
    pub action: Action,
    /// `None` while the provider is asked.
    pub outcome: Option<Outcome>,
}

/// A resource: the account that holds it, and its kind with the name the provider tells it from
/// its siblings by. The kind names the provider.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Resource {
    /// The account: its directory's name under `providers/<provider>/`, lower-case DNS labels
    /// joined by dots.
    pub account: String,
    /// The kind and its name.
    pub kind: Kind,
}

/// A kind of each provider, with the resource's name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Kind {
    /// A Compute Engine resource.
    Google(google::Kind),
    /// A Cloudflare resource.
    Cloudflare(cloudflare::Kind),
    /// A GitHub resource.
    Github(github::Kind),
    /// A Resend resource.
    Resend(resend::Kind),
}

/// A provider, as OpenTofu names it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display, strum::EnumString,
)]
#[strum(serialize_all = "lowercase")]
pub enum Provider {
    /// Google Cloud: Compute Engine and Cloud Storage.
    Google,
    /// Cloudflare: DNS records, zone settings and bot management.
    Cloudflare,
    /// GitHub: organizations, memberships, repositories and deploy keys.
    Github,
    /// Resend: sending domains.
    Resend,
}

/// Each kind of each provider, as `(provider, kind)`, in the order the pass creates them; it
/// deletes them in the reverse order.
pub(crate) const ORDER: [(Provider, &str); 11] = [
    (Provider::Google, "address"),
    (Provider::Google, "instance"),
    (Provider::Google, "firewall"),
    (Provider::Cloudflare, "dns_record"),
    (Provider::Cloudflare, "setting"),
    (Provider::Cloudflare, "bot_management"),
    (Provider::Github, "organization"),
    (Provider::Github, "membership"),
    (Provider::Github, "repository"),
    (Provider::Github, "deploy_key"),
    (Provider::Resend, "domain"),
];

impl Kind {
    /// Returns the provider whose API holds the kind. Public for `tests/plan.rs`, which keys
    /// what each account holds by it.
    #[must_use]
    pub fn provider(&self) -> Provider {
        match self {
            Kind::Google(_) => Provider::Google,
            Kind::Cloudflare(_) => Provider::Cloudflare,
            Kind::Github(_) => Provider::Github,
            Kind::Resend(_) => Provider::Resend,
        }
    }

    /// Returns the kind's name, as its provider names it: `dns_record`, `repository`.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Kind::Google(kind) => kind.name(),
            Kind::Cloudflare(kind) => kind.name(),
            Kind::Github(kind) => kind.name(),
            Kind::Resend(kind) => kind.name(),
        }
    }

    /// Returns whether `self`, a declared or owned kind, names `listed`, a kind a provider's
    /// listing holds: they are equal, or `self` is a DNS record whose key leaves out the content.
    pub(crate) fn names(&self, listed: &Kind) -> bool {
        match (self, listed) {
            (Kind::Cloudflare(kind), Kind::Cloudflare(listed)) => kind.names(listed),
            _ => self == listed,
        }
    }

    /// Returns whether the provider creates an object of this kind on request. A zone's setting,
    /// its bot management and an organization exist with their parent.
    pub(crate) fn creates(&self) -> bool {
        !matches!(
            self,
            Kind::Cloudflare(
                cloudflare::Kind::Setting { .. } | cloudflare::Kind::BotManagement { .. }
            ) | Kind::Github(github::Kind::Organization { .. })
        )
    }

    /// Returns whether belmont deletes an object of this kind on request: each kind the
    /// provider creates, but a repository, which it archives.
    pub(crate) fn deletes(&self) -> bool {
        self.creates() && !self.archives()
    }

    /// Returns whether belmont archives an object of this kind where it would delete one: a
    /// repository.
    pub(crate) fn archives(&self) -> bool {
        matches!(self, Kind::Github(github::Kind::Repository { .. }))
    }

    /// Returns whether the kind is a host's machine, which boots the host's stamped image.
    pub(crate) fn boots(&self) -> bool {
        matches!(self, Kind::Google(google::Kind::Instance { .. }))
    }

    /// Returns the position of the kind's step in [`ORDER`].
    pub(crate) fn step(&self) -> usize {
        let kind = (self.provider(), self.name());
        ORDER
            .iter()
            .position(|listed| *listed == kind)
            .expect("ORDER holds every kind")
    }
}

/// What a provider is asked to do, or what the cluster records without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum Action {
    /// Create the resource.
    Create,
    /// Own a resource the provider holds: with no call when it bears the cluster's id, and with
    /// the call that writes the id where its kind holds one when it is adopted.
    Import,
    /// Set the declared fields that differ, or archive a removed repository.
    Update,
    /// Delete the resource.
    Delete,
    /// Leave the resource at the provider and end the cluster's ownership of it.
    Orphan,
}

/// What came of asking the provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    /// The provider did it; its id of the resource.
    Done(String),
    /// The provider answered no: its status, code and message.
    Refused(String),
    /// No answer was read: a timeout, a lost connection, or a server error.
    Unknown(String),
}

impl Format for Provision {
    const NAME: &'static str = "a provision record";
}

impl Payload for Provision {
    const TOPIC: &'static str = "provision";
}

impl fmt::Display for Resource {
    /// Writes `<provider>/<account>/<kind>/<name>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let provider = self.kind.provider();
        let account = &self.account;
        match &self.kind {
            Kind::Google(kind) => write!(f, "{provider}/{account}/{kind}"),
            Kind::Cloudflare(kind) => write!(f, "{provider}/{account}/{kind}"),
            Kind::Github(kind) => write!(f, "{provider}/{account}/{kind}"),
            Kind::Resend(kind) => write!(f, "{provider}/{account}/{kind}"),
        }
    }
}

impl fmt::Display for Provision {
    /// Writes the resource and the action, then the id, or the refusal or the unknown outcome.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.resource, self.action)?;
        match &self.outcome {
            None => Ok(()),
            Some(Outcome::Done(id)) if id.is_empty() => Ok(()),
            Some(Outcome::Done(id)) => write!(f, " {id}"),
            Some(Outcome::Refused(message)) => write!(f, " refused: {message}"),
            Some(Outcome::Unknown(message)) => write!(f, " unknown: {message}"),
        }
    }
}

/// What the fold holds of one resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// A creation or an import was begun at `offset` by `author`, and no outcome settles it.
    Pending {
        /// The record that began it.
        offset: Offset,
        /// The endpoint that appended it.
        author: EndpointId,
    },
    /// The cluster owns it; the provider's id.
    Owned(String),
}

/// The fold of the `provision` topic: each resource the cluster owns or has begun to create, and
/// the topic's newest record, which a conditional append of the next `Provision` names.
///
/// [`Provisions::insert`] is the fold's function, idempotent under redelivery:
///
/// | Record | The fold |
/// |---|---|
/// | `Create` or `Import`, no outcome | pending, unless owned |
/// | `Create` or `Import`, `Done(id)` | owned, with the id |
/// | `Create` or `Import`, `Refused` | absent, unless owned |
/// | `Create` or `Import`, `Unknown` | pending, unless owned |
/// | `Update`, `Done(id)` | the id, when owned |
/// | `Delete` with `Done`, or `Orphan` | absent |
/// | any other | unchanged |
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provisions {
    states: BTreeMap<Resource, State>,
    newest: Option<Offset>,
}

impl Provisions {
    /// Folds `record` in.
    pub fn insert(&mut self, record: Record<Provision>) {
        self.newest = Some(record.offset);
        let Provision {
            resource,
            action,
            outcome,
        } = record.payload;
        let owned = matches!(self.states.get(&resource), Some(State::Owned(_)));
        let pending = State::Pending {
            offset: record.offset,
            author: record.author,
        };
        match (action, outcome) {
            (Action::Create | Action::Import, Some(Outcome::Done(id))) => {
                self.states.insert(resource, State::Owned(id));
            }
            (Action::Create | Action::Import, None) if !owned => {
                self.states.insert(resource, pending);
            }
            (Action::Create | Action::Import, Some(Outcome::Unknown(_))) if !owned => {
                self.states.entry(resource).or_insert(pending);
            }
            (Action::Create | Action::Import, Some(Outcome::Refused(_))) if !owned => {
                self.states.remove(&resource);
            }
            (Action::Update, Some(Outcome::Done(id))) if owned => {
                self.states.insert(resource, State::Owned(id));
            }
            (Action::Delete, Some(Outcome::Done(_))) | (Action::Orphan, _) => {
                self.states.remove(&resource);
            }
            _ => {}
        }
    }

    /// Returns what the fold holds of `resource`. Public for `tests/plan.rs`, which holds the
    /// fold's state of each resource to its known answer.
    #[must_use]
    pub fn get(&self, resource: &Resource) -> Option<&State> {
        self.states.get(resource)
    }

    /// Returns each resource the fold holds, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&Resource, &State)> {
        self.states.iter()
    }

    /// Returns the topic's newest record.
    #[must_use]
    pub fn newest(&self) -> Option<Offset> {
        self.newest
    }
}
