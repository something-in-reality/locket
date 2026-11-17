//! provision: brings the provider accounts a cluster declares to their declarations.
//!
//! A resource is one kind of object an API holds. A plan is pure: a declared object the API lacks
//! is created, one whose declared fields differ is updated, and an owned object no declaration
//! names is deleted when its kind prunes. A pass observes each kind, plans, applies, observes
//! again, and requires an empty plan. The pass holds no state: every pass starts from what the
//! APIs hold.
//!
//! [`Declaration::open`] reads a cluster's `providers` directory,
//! `<declaration>/clusters/<name>/providers`: `cloudflare/account.toml` names the account by its
//! `id`, and each `cloudflare/zones/<zone>.toml` declares the zone's `[records.<label>]` in the
//! body Cloudflare's API creates a DNS record from. [`Declaration::reconcile`] adds what the apps
//! derive: one [`Tunnel`], whose ingress routes each public hostname to one service, and a proxied
//! CNAME to the tunnel for each hostname, in the zone that contains it. The kinds, in the pass's
//! order:
//!
//! | Kind                   | Key                                    | Updates      | Prunes |
//! |------------------------|----------------------------------------|--------------|--------|
//! | `tunnel`               | its name                               | its secret   | no     |
//! | `tunnel_configuration` | its tunnel's name                      | its ingress  | no     |
//! | `zone`                 | its name                               | no           | no     |
//! | `dns_record`           | its type, name and content; a CNAME by its name | yes | yes, except read-only records |
//!
//! An account serves several clusters, each with its own tunnel, so a tunnel outside the
//! declaration stays. A zone is declared by one cluster and its file is the whole zone, so each
//! record its file and the tunnel's hostnames leave out is deleted, unattended.
//!
//! # Examples
//!
//! ```no_run
//! use std::collections::BTreeSet;
//! use std::path::Path;
//!
//! use provision::{Declaration, Mode, Tunnel};
//! use secrecy::{SecretSlice, SecretString};
//!
//! # async fn example(
//! #     declaration: &Path,
//! #     token: SecretString,
//! #     secret: SecretSlice<u8>,
//! # ) -> provision::Result<()> {
//! let tunnel = Tunnel {
//!     name: "server".to_owned(),
//!     secret,
//!     service: "http://127.0.0.1:8080".to_owned(),
//!     hostnames: BTreeSet::from(["status.example.dev".to_owned()]),
//! };
//! let report = Declaration::open(declaration.join("clusters/example/providers"))?
//!     .reconcile(&token, &tunnel, Mode::Apply)
//!     .await?;
//! let credentials = report.credentials.expect("an applied pass holds the tunnel");
//! # Ok(())
//! # }
//! ```

mod declaration;
mod error;
mod pass;
mod providers;
mod resource;

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use secrecy::{SecretSlice, SecretString};
use uuid::Uuid;

pub use error::{Error, Result};
use pass::Pass;
use providers::cloudflare;

/// The provider accounts a cluster declares: its `providers` directory.
#[derive(Debug)]
pub struct Declaration {
    cloudflare: cloudflare::Declaration,
}

impl Declaration {
    /// Reads and parses the `providers` directory at `path`: `cloudflare/account.toml` and each
    /// `cloudflare/zones/<zone>.toml`.
    ///
    /// # Errors
    ///
    /// A file that does not read or parse, and an entry of `zones` other than a `<zone>.toml`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            cloudflare: cloudflare::Declaration::read(&path.as_ref().join("cloudflare"))?,
        })
    }

    /// Brings the declared accounts and `tunnel` to their declarations in one pass, authorised
    /// with Cloudflare's API `token`, and returns what the pass changed with the tunnel's
    /// credentials.
    ///
    /// # Errors
    ///
    /// A hostname outside every declared zone, before any request; the first refusal of an API;
    /// a key declared twice; a kind whose plan is not empty after it applied.
    pub async fn reconcile(
        &self,
        token: &SecretString,
        tunnel: &Tunnel,
        mode: Mode,
    ) -> Result<Report> {
        self.reconcile_at(cloudflare::ENDPOINT, token, tunnel, mode)
            .await
    }

    /// Runs [`Declaration::reconcile`] against the Cloudflare API at `endpoint`.
    async fn reconcile_at(
        &self,
        endpoint: &str,
        token: &SecretString,
        tunnel: &Tunnel,
        mode: Mode,
    ) -> Result<Report> {
        let mut pass = Pass::new(mode);
        let credentials =
            cloudflare::reconcile(&mut pass, endpoint, token, &self.cloudflare, tunnel).await?;
        Ok(Report {
            changes: pass.into(),
            credentials,
        })
    }
}

/// The Cloudflare Tunnel that routes the cluster's public hostnames to one service on the
/// provisioner's host.
#[derive(Clone, Debug)]
pub struct Tunnel {
    /// The tunnel's name, which identifies it in the account.
    pub name: String,
    /// The secret cloudflared runs the tunnel with: at least 32 bytes.
    pub secret: SecretSlice<u8>,
    /// The origin service cloudflared proxies each hostname to, such as `http://127.0.0.1:8080`.
    pub service: String,
    /// The public hostnames the tunnel routes, each in a declared zone.
    pub hostnames: BTreeSet<String>,
}

/// What a pass does with its plans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Plans each kind against the objects the API holds and changes nothing. The objects under a
    /// tunnel or zone the account lacks are planned by the pass that creates it.
    Plan,
    /// Applies each kind's plan and requires the plan after it to be empty.
    Apply,
}

/// What a pass changed, or under [`Mode::Plan`] would change, and the tunnel's credentials.
#[derive(Debug)]
pub struct Report {
    /// Each change, one line each: `+ <kind> <key>` creates, `~ <kind> <key>: <fields>` updates
    /// the fields named, and `- <kind> <key>` deletes.
    pub changes: Vec<String>,
    /// The credentials of the caller's tunnel; `None` when the account lacks it, which only a
    /// plan leaves.
    pub credentials: Option<Credentials>,
}

impl fmt::Display for Report {
    /// Writes each change on its own line.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.changes
            .iter()
            .try_for_each(|change| writeln!(formatter, "{change}"))
    }
}

/// The credentials cloudflared runs a tunnel with, as its credentials file holds them.
#[derive(Clone, Debug)]
pub struct Credentials {
    /// The id of the account that holds the tunnel.
    pub account_tag: String,
    /// The tunnel's id.
    pub tunnel_id: Uuid,
    /// The tunnel's secret.
    pub tunnel_secret: SecretSlice<u8>,
}

#[cfg(test)]
mod tests;
