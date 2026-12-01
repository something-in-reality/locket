//! [`Resource`]: one object an account holds, named by its account and its [`Kind`], which
//! names its [`Provider`].

use std::fmt;
use std::time::Duration;

use serde_json::Value as Json;

use crate::kind::{Exists, Info, Kind as _, Removal, Step};
use crate::plan::{Difference, Fields};
use crate::provider::Provider as _;
use crate::{cloudflare, github, google_cloud, google_workspace, resend};

/// A resource: the account that holds it, and its kind with the name the provider tells it from
/// its siblings by. The kind names the provider.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Resource {
    /// The account: its directory's name under `services/<provider>/`, lower-case DNS labels
    /// joined by dots.
    pub account: String,
    /// The kind and its name.
    pub kind: Kind,
}

/// A kind of each provider's API, with the resource's name: Cloudflare's zones and its R2 are
/// two.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A Cloudflare resource of a zone.
    Cloudflare(cloudflare::Kind),
    /// A Cloudflare resource of R2.
    R2(cloudflare::r2::Kind),
    /// A GitHub resource.
    Github(github::Kind),
    /// A Resend resource.
    Resend(resend::Kind),
    /// A Google Workspace resource.
    GoogleWorkspace(google_workspace::Kind),
    /// A Google Cloud resource.
    GoogleCloud(google_cloud::Kind),
}

/// A provider: the company whose API holds the owner's accounts, as OpenTofu names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Provider {
    /// Cloudflare: a zone's DNS records, settings and bot management, and an account's R2
    /// buckets.
    Cloudflare,
    /// GitHub: organizations, memberships, repositories and deploy keys.
    Github,
    /// Resend: sending domains.
    Resend,
    /// Google Workspace: a domain's users, their send-as addresses, and its groups.
    #[strum(serialize = "google-workspace")]
    GoogleWorkspace,
    /// Google Cloud: a project's instances of the cluster's cloud hosts, with their network,
    /// addresses and firewall rules.
    #[strum(serialize = "google-cloud")]
    GoogleCloud,
}

impl Kind {
    /// Returns the provider whose API holds the kind.
    #[must_use]
    pub fn provider(&self) -> Provider {
        match self {
            Kind::Cloudflare(_) | Kind::R2(_) => Provider::Cloudflare,
            Kind::Github(_) => Provider::Github,
            Kind::Resend(_) => Provider::Resend,
            Kind::GoogleWorkspace(_) => Provider::GoogleWorkspace,
            Kind::GoogleCloud(_) => Provider::GoogleCloud,
        }
    }

    /// Returns the kind's name, as its provider names it: `dns_record`, `repository`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Cloudflare(kind) => kind.into(),
            Kind::R2(kind) => kind.into(),
            Kind::Github(kind) => kind.into(),
            Kind::Resend(kind) => kind.into(),
            Kind::GoogleWorkspace(kind) => kind.into(),
            Kind::GoogleCloud(kind) => kind.into(),
        }
    }

    /// Returns the kind's key, what tells the object from its siblings, as the kind writes it
    /// after `<name>/`: `TXT/012.dev`, `website`; empty for the one object of a kind, as
    /// `bot_management`.
    #[must_use]
    pub fn key(&self) -> String {
        let written = match self {
            Kind::Cloudflare(kind) => kind.to_string(),
            Kind::R2(kind) => kind.to_string(),
            Kind::Github(kind) => kind.to_string(),
            Kind::Resend(kind) => kind.to_string(),
            Kind::GoogleWorkspace(kind) => kind.to_string(),
            Kind::GoogleCloud(kind) => kind.to_string(),
        };
        let key = written.strip_prefix(self.name()).unwrap_or(&written);
        key.strip_prefix('/').unwrap_or(key).to_owned()
    }

    /// Returns what the plan and the pass know of the kind, as its provider states it.
    pub(crate) fn info(&self) -> &'static Info {
        match self {
            Kind::Cloudflare(kind) => kind.info(),
            Kind::R2(kind) => kind.info(),
            Kind::Github(kind) => kind.info(),
            Kind::Resend(kind) => kind.info(),
            Kind::GoogleWorkspace(kind) => kind.info(),
            Kind::GoogleCloud(kind) => kind.info(),
        }
    }

    /// Returns whether `self`, a declared kind, names `listed`, a kind a provider's listing
    /// holds, as its provider matches names.
    pub(crate) fn names(&self, listed: &Kind) -> bool {
        match (self, listed) {
            (Kind::Cloudflare(kind), Kind::Cloudflare(listed)) => kind.names(listed),
            (Kind::R2(kind), Kind::R2(listed)) => kind.names(listed),
            (Kind::Github(kind), Kind::Github(listed)) => kind.names(listed),
            (Kind::Resend(kind), Kind::Resend(listed)) => kind.names(listed),
            (Kind::GoogleWorkspace(kind), Kind::GoogleWorkspace(listed)) => kind.names(listed),
            (Kind::GoogleCloud(kind), Kind::GoogleCloud(listed)) => kind.names(listed),
            _ => false,
        }
    }

    /// Returns the kind's key without its discriminator, with the field and value that hold it,
    /// as its provider states it ([`Kind::discriminator`](crate::kind::Kind::discriminator)).
    pub(crate) fn discriminator(&self) -> Option<(Kind, String, Json)> {
        match self {
            Kind::Cloudflare(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::Cloudflare(kind), field, value)),
            Kind::R2(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::R2(kind), field, value)),
            Kind::Github(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::Github(kind), field, value)),
            Kind::Resend(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::Resend(kind), field, value)),
            Kind::GoogleWorkspace(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::GoogleWorkspace(kind), field, value)),
            Kind::GoogleCloud(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::GoogleCloud(kind), field, value)),
        }
    }

    /// Returns whether `held`, the value of `field` the provider holds, agrees with `declared`,
    /// as the kind compares them.
    pub(crate) fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match self {
            Kind::Cloudflare(kind) => kind.agrees(field, held, declared),
            Kind::R2(kind) => kind.agrees(field, held, declared),
            Kind::Github(kind) => kind.agrees(field, held, declared),
            Kind::Resend(kind) => kind.agrees(field, held, declared),
            Kind::GoogleWorkspace(kind) => kind.agrees(field, held, declared),
            Kind::GoogleCloud(kind) => kind.agrees(field, held, declared),
        }
    }

    /// Returns whether setting `difference` needs a new object, as the kind states.
    pub(crate) fn replaces(&self, difference: &Difference) -> bool {
        match self {
            Kind::Cloudflare(kind) => kind.replaces(difference),
            Kind::R2(kind) => kind.replaces(difference),
            Kind::Github(kind) => kind.replaces(difference),
            Kind::Resend(kind) => kind.replaces(difference),
            Kind::GoogleWorkspace(kind) => kind.replaces(difference),
            Kind::GoogleCloud(kind) => kind.replaces(difference),
        }
    }

    /// Returns the fields of `declared` the plan compares with `held`, as the kind states.
    pub(crate) fn compared(&self, held: &Fields<Json>, declared: &Fields<Json>) -> Fields<Json> {
        match self {
            Kind::Cloudflare(kind) => kind.compared(held, declared),
            Kind::R2(kind) => kind.compared(held, declared),
            Kind::Github(kind) => kind.compared(held, declared),
            Kind::Resend(kind) => kind.compared(held, declared),
            Kind::GoogleWorkspace(kind) => kind.compared(held, declared),
            Kind::GoogleCloud(kind) => kind.compared(held, declared),
        }
    }

    /// Returns the fields the kind declares where a declaration leaves them out, with their
    /// values.
    pub(crate) fn defaults(&self) -> Fields<Json> {
        match self {
            Kind::Cloudflare(kind) => kind.defaults(),
            Kind::R2(kind) => kind.defaults(),
            Kind::Github(kind) => kind.defaults(),
            Kind::Resend(kind) => kind.defaults(),
            Kind::GoogleWorkspace(kind) => kind.defaults(),
            Kind::GoogleCloud(kind) => kind.defaults(),
        }
    }

    /// Returns how belmont removes an object of this kind, when the provider creates one on
    /// request.
    pub(crate) fn removal(&self) -> Option<Removal> {
        match self.info().exists {
            Exists::OnRequest(removal) => Some(removal),
            Exists::WithParent => None,
        }
    }

    /// Returns whether the provider creates an object of this kind on request.
    pub(crate) fn creates(&self) -> bool {
        self.removal().is_some()
    }

    /// Returns the field an archived object of this kind holds true, when belmont archives one
    /// where it would delete it.
    pub(crate) fn archived(&self) -> Option<&'static str> {
        match self.removal()? {
            Removal::Archive { field, .. } => Some(field),
            Removal::Delete => None,
        }
    }

    /// Returns the kind's step.
    pub(crate) fn step(&self) -> Step {
        self.info().step
    }
}

impl Provider {
    /// Returns the least time between two writes of the provider's token, as the provider
    /// states it.
    pub(crate) fn write_gap(self) -> Duration {
        match self {
            Provider::Cloudflare => cloudflare::Client::WRITE_GAP,
            Provider::Github => github::Client::WRITE_GAP,
            Provider::Resend => resend::Client::WRITE_GAP,
            Provider::GoogleWorkspace => google_workspace::Client::WRITE_GAP,
            Provider::GoogleCloud => google_cloud::Client::WRITE_GAP,
        }
    }
}

impl fmt::Display for Resource {
    /// Writes `<provider>/<account>/<kind>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let provider = self.kind.provider();
        let account = &self.account;
        match &self.kind {
            Kind::Cloudflare(kind) => write!(f, "{provider}/{account}/{kind}"),
            Kind::R2(kind) => write!(f, "{provider}/{account}/{kind}"),
            Kind::Github(kind) => write!(f, "{provider}/{account}/{kind}"),
            Kind::Resend(kind) => write!(f, "{provider}/{account}/{kind}"),
            Kind::GoogleWorkspace(kind) => write!(f, "{provider}/{account}/{kind}"),
            Kind::GoogleCloud(kind) => write!(f, "{provider}/{account}/{kind}"),
        }
    }
}
