//! [`Unit`], a systemd service that joins the locket under its own key, and its [`Grant`].

use identity::{Host, Id, Name};
use log::{Prefix, Topic};
use net::Alpn;
use serde::{Deserialize, Serialize};

/// A systemd service of a host that joins the locket under its own key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    /// The host it runs on.
    pub host: Id<Host>,
    /// Its name, by which its host derives its seed.
    pub name: Name,
    /// Its id, its seed's endpoint id.
    pub id: Id<identity::Unit>,
    /// What it may do in the locket.
    #[serde(default)]
    pub grant: Grant,
}

impl Unit {
    /// The name of the core's own unit that takes jobs and appends their runs, granted by the
    /// core's rule and by no grant of appends ([`Topology::new`](crate::Topology::new)).
    pub const BUILDER: &'static str = "builder";

    /// Returns whether the unit is a builder: the core's unit [`Unit::BUILDER`].
    #[must_use]
    pub fn is_builder(&self) -> bool {
        self.name.as_str() == Unit::BUILDER
    }
}

/// What a unit may do in the locket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grant {
    /// The prefixes it appends to, among them the entries naming the blobs it keeps. No other
    /// unit is granted one of them.
    pub append: Vec<Prefix>,
    /// The prefixes it reads beside those.
    pub read: Vec<Prefix>,
    /// The protocols its endpoint serves to the locket's principals.
    pub serves: Vec<Alpn>,
}

impl Grant {
    /// Returns whether the grant appends to `topic`: one of its `append` prefixes holds it.
    #[must_use]
    pub fn appends(&self, topic: &Topic) -> bool {
        self.append.iter().any(|prefix| prefix.contains(topic))
    }

    /// Returns whether the grant reads `topic`: one of its prefixes, `append` or `read`, holds it.
    #[must_use]
    pub fn reads(&self, topic: &Topic) -> bool {
        self.appends(topic) || self.read.iter().any(|prefix| prefix.contains(topic))
    }
}
