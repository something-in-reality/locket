//! [`Resource`]: one object an account holds, named by its account and its [`Kind`], which
//! names its [`Provider`].

use std::fmt;
use std::str::FromStr;

use serde_json::Value as Json;

use crate::forge::{self, Forge};
use crate::kind::{self, Exists, Info, Kind as _, Removal, Step};
use crate::{cloudflare, google_cloud, resend};

/// A resource: the account that holds it, and its kind with the name the provider tells it from
/// its siblings by. The kind names the provider.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Resource {
    /// The account: its directory's name under `accounts/<provider>/`, lower-case DNS labels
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
    /// A forge's resource.
    Forge(forge::Kind),
    /// A Resend resource.
    Resend(resend::Kind),
    /// A Google Cloud resource.
    GoogleCloud(google_cloud::Kind),
}

/// A provider: the company whose API holds the owner's accounts, as OpenTofu names it.
///
/// `Display` and `FromStr` use the name of its directory under `accounts/`: `cloudflare`, a
/// forge's (`github`), `resend` and `google-cloud`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    /// Cloudflare: a zone's DNS records, settings and bot management, and an account's R2
    /// buckets.
    Cloudflare,
    /// A forge: organizations, memberships, repositories and deploy keys.
    Forge(Forge),
    /// Resend: sending domains.
    Resend,
    /// Google Cloud: a project's instances of the locket's cloud hosts, with their network,
    /// addresses and firewall rules.
    GoogleCloud,
}

impl fmt::Display for Provider {
    /// Writes the name of the provider's directory under `accounts/`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Provider::Cloudflare => f.write_str("cloudflare"),
            Provider::Forge(forge) => forge.fmt(f),
            Provider::Resend => f.write_str("resend"),
            Provider::GoogleCloud => f.write_str("google-cloud"),
        }
    }
}

impl FromStr for Provider {
    type Err = strum::ParseError;

    /// Parses the name of a provider's directory under `accounts/`.
    ///
    /// # Errors
    ///
    /// [`strum::ParseError::VariantNotFound`] if `name` names no provider.
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "cloudflare" => Ok(Provider::Cloudflare),
            "resend" => Ok(Provider::Resend),
            "google-cloud" => Ok(Provider::GoogleCloud),
            name => name.parse().map(Provider::Forge),
        }
    }
}

impl Kind {
    /// Returns the provider whose API holds the kind.
    #[must_use]
    pub fn provider(&self) -> Provider {
        match self {
            Kind::Cloudflare(_) | Kind::R2(_) => Provider::Cloudflare,
            Kind::Forge(kind) => Provider::Forge(kind.forge()),
            Kind::Resend(_) => Provider::Resend,
            Kind::GoogleCloud(_) => Provider::GoogleCloud,
        }
    }

    /// Returns the kind's name, as its provider names it: `dns_record`, `repository`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Cloudflare(kind) => kind.into(),
            Kind::R2(kind) => kind.into(),
            Kind::Forge(kind) => kind.into(),
            Kind::Resend(kind) => kind.into(),
            Kind::GoogleCloud(kind) => kind.into(),
        }
    }

    /// Returns the kind's key, what tells the object from its siblings, as the kind writes it
    /// after `<name>/`: `TXT/012.dev`, `website`; empty for the one object of a kind, as
    /// `bot_management`.
    #[must_use]
    pub fn key(&self) -> String {
        let written = self.own().to_string();
        let key = written.strip_prefix(self.name()).unwrap_or(&written);
        key.strip_prefix('/').unwrap_or(key).to_owned()
    }

    /// Returns the kind as its provider states it, which the plan and the pass ask what they know
    /// of it ([`kind::Kind`]): its [`Info`], its defaults, the fields it compares, how a held value
    /// agrees with a declared one, and what needs a new object.
    pub(crate) fn own(&self) -> &dyn kind::Kind {
        match self {
            Kind::Cloudflare(kind) => kind,
            Kind::R2(kind) => kind,
            Kind::Forge(kind) => kind,
            Kind::Resend(kind) => kind,
            Kind::GoogleCloud(kind) => kind,
        }
    }

    /// Returns what the plan and the pass know of the kind, as its provider states it.
    pub(crate) fn info(&self) -> &'static Info {
        self.own().info()
    }

    /// Returns whether `self`, a declared kind, names `listed`, a kind a provider's listing
    /// holds, as its provider matches names.
    pub(crate) fn names(&self, listed: &Kind) -> bool {
        match (self, listed) {
            (Kind::Cloudflare(kind), Kind::Cloudflare(listed)) => kind.names(listed),
            (Kind::R2(kind), Kind::R2(listed)) => kind.names(listed),
            (Kind::Forge(kind), Kind::Forge(listed)) => kind.names(listed),
            (Kind::Resend(kind), Kind::Resend(listed)) => kind.names(listed),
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
            Kind::Forge(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::Forge(kind), field, value)),
            Kind::Resend(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::Resend(kind), field, value)),
            Kind::GoogleCloud(kind) => kind
                .discriminator()
                .map(|(kind, field, value)| (Kind::GoogleCloud(kind), field, value)),
        }
    }

    /// Returns how locket removes an object of this kind, when the provider creates one on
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

    /// Returns the field an archived object of this kind holds true, when locket archives one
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

impl fmt::Display for Resource {
    /// Writes `<provider>/<account>/<kind>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let provider = self.kind.provider();
        write!(f, "{provider}/{}/{}", self.account, self.kind.own())
    }
}
