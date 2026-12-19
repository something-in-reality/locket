//! `google-cloud`: creates machines and buckets in a Google Cloud project.
//!
//! It exports `locket:infrastructure/machine` and `locket:infrastructure/bucket`. Its account is a
//! project, `accounts.google-cloud.<project>`, whose settings name the location where buckets
//! are created (`Settings`). It calls Google's APIs through `wasi:http/client`, granted the hosts
//! listed in `component.toml`, as the service account whose JSON key is stored in the setting
//! `TOKEN`; the service account needs Compute Admin and Storage Admin in each project. It
//! obtains the service account's access token for each request. A machine is created from the
//! provision of the request that creates it: its image, as the request's stream, and its host's
//! credential.
//!
//! A machine is a Compute Engine instance, `<locket>-<host>`, on the locket's network,
//! `<locket>`, in auto mode with an MTU of 1500, made before the locket's first machine and
//! deleted after its last, with the static external address `<locket>-<host>` of its region,
//! reserved before it is made and released after it is deleted. Its settings are its options in
//! `machine.nix`: `zone`, `machine-type`, `disk` and `snapshots = { every, keep }`. Its boot
//! disk's snapshot schedule is the resource policy `<locket>-<host>` of its region, made after
//! the instance, attached to its boot disk, changed in place, and deleted after the instance. A
//! machine whose zone or platform changes is replaced: its instance is deleted, then made again
//! with the address of its region. Its boot disk is made from its image, imported as the image
//! `<locket>-<host>-boot`, with the provision's credential written on its ESP
//! ([`infrastructure::disk::Stamp`]).
//! The image is imported through a staging bucket, `<project>-<locket>-<host>`; the image and the
//! bucket are deleted once the instance is made, with each other image the locket labelled. Its
//! ports are admitted from anywhere by its firewall rule, `<locket>-<host>`. A host's bucket is a
//! Cloud Storage bucket, `<project>-<locket>-<host>-<name>`. What the provider makes is labelled
//! `locket` with the locket's id in z-base-32, its setting `locket-id`, or names the locket as its
//! [owner](infrastructure::owner) in its description: what carries it is what a plan holds, and a stated
//! name the project holds without it is refused.

use bindings::exports::locket::infrastructure::bucket::Guest as Buckets;
use bindings::exports::locket::infrastructure::machine::{Guest as Machines, Provision};
use locket::schema::Result;
use locket::schema::provider::bucket::{Bucket, BucketAccess};
use locket::schema::provider::machine::{Held, Machine};
use locket::schema::provider::{Account, Change, Outcome};
use locket::setting;
use locket::types;

use crate::account::Settings;
use crate::bucket::Stored;
use crate::error::Error;
use crate::machine::Locket;
use crate::project::{Instances, Project};

mod account;
mod archive;
mod auth;
mod bucket;
mod client;
mod error;
mod machine;
mod pool;
mod project;
mod settings;
mod wire;

/// The setting that contains the service account's key.
pub(crate) const TOKEN: &str = "token";

/// The component, which exports `locket:infrastructure/machine` and `locket:infrastructure/bucket`.
struct Component;

impl Machines for Component {
    async fn plan(
        account: Account,
        machines: Vec<Machine>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        let machines = stated(&machines)?;
        infrastructure::plan::<Instances>(&project(&account)?, &machines).await
    }

    async fn apply(
        account: Account,
        machines: Vec<Machine>,
        consented: Change,
    ) -> std::result::Result<Outcome, types::Error> {
        let machines = stated(&machines)?;
        let project = project(&account)?;
        infrastructure::change::<Instances>(&project, &machines, &consented).await
    }

    async fn create(
        account: Account,
        machines: Vec<Machine>,
        consented: Change,
        provision: Provision,
    ) -> std::result::Result<Outcome, types::Error> {
        let machines = stated(&machines)?;
        let project = project(&account)?;
        infrastructure::apply::<Instances>(&project, &machines, &consented, provision).await
    }

    async fn machines(account: Account) -> std::result::Result<Vec<Held>, types::Error> {
        Ok(project(&account)?.machines().await?)
    }
}

impl Buckets for Component {
    async fn plan(
        account: Account,
        buckets: Vec<Bucket>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        let (project, stored) = stored(&account, &buckets)?;
        let pools = pool::stated(&buckets, &locket()?)?;
        let bindings = pool::bindings(&buckets, &stored);
        let mut changes =
            infrastructure::plan::<project::Buckets>(&project, &once(&stored)).await?;
        changes.extend(infrastructure::plan::<pool::Pools>(&project, &pools).await?);
        changes.extend(infrastructure::plan::<pool::Bindings>(&project, &bindings).await?);
        Ok(changes)
    }

    async fn apply(
        account: Account,
        buckets: Vec<Bucket>,
        consented: Change,
    ) -> std::result::Result<Outcome, types::Error> {
        let (project, stored) = stored(&account, &buckets)?;
        let outcome = match consented.resource().kind.as_str() {
            pool::POOL => {
                let pools = pool::stated(&buckets, &locket()?)?;
                infrastructure::apply::<pool::Pools>(&project, &pools, &consented, ()).await?
            }
            pool::BINDING => {
                let bindings = pool::bindings(&buckets, &stored);
                infrastructure::apply::<pool::Bindings>(&project, &bindings, &consented, ()).await?
            }
            _ => {
                infrastructure::apply::<project::Buckets>(&project, &once(&stored), &consented, ())
                    .await?
            }
        };
        Ok(outcome)
    }

    async fn access(
        account: Account,
        buckets: Vec<Bucket>,
    ) -> std::result::Result<Vec<BucketAccess>, types::Error> {
        if buckets.is_empty() {
            return Ok(Vec::new());
        }
        let (project, stored) = stored(&account, &buckets)?;
        let number = project.number().await?;
        let locket = locket()?;
        let access = buckets
            .iter()
            .zip(&stored)
            .map(|(bucket, stored)| bucket::access(bucket, stored, &number, &locket));
        Ok(access.collect())
    }
}

/// Returns the locket named by the settings.
fn locket() -> Result<Locket> {
    Ok(Locket {
        name: setting(locket::schema::setting::LOCKET)?,
        id: setting(locket::schema::setting::LOCKET_ID)?,
    })
}

/// Returns the project `account`, accessed as the service account whose key is in the settings.
fn project(account: &Account) -> Result<Project> {
    let key = auth::key(&setting::<String>(TOKEN)?)?;
    Ok(Project::new(account.name.clone(), key, locket()?))
}

/// Returns `machines` with their settings parsed ([`machine::stated`]).
///
/// # Errors
///
/// Returns the error of the first machine that [`machine::stated`] refuses.
fn stated(machines: &[Machine]) -> std::result::Result<Vec<machine::Machine>, Error> {
    machines.iter().map(machine::stated).collect()
}

/// Returns each bucket of `stored` once: the locket's bucket has a record for each writer.
fn once(stored: &[Stored]) -> Vec<Stored> {
    let mut seen = std::collections::BTreeSet::new();
    let unique = stored
        .iter()
        .filter(|stored| seen.insert(stored.name.clone()));
    unique.cloned().collect()
}

/// Returns the project `account`, and the Cloud Storage bucket in that project for each of
/// `buckets`.
///
/// # Errors
///
/// Returns [`infrastructure::InvalidSettings`] if the account's settings are malformed, and
/// [`Error::NoBuckets`] if they have no `buckets` and `buckets` is not empty.
fn stored(account: &Account, buckets: &[Bucket]) -> Result<(Project, Vec<Stored>)> {
    let what = format!("project `{}`", account.name);
    let settings: Settings = infrastructure::settings(&what, &account.settings)?;
    let locket = locket()?;
    let stored = buckets
        .iter()
        .map(|stated| bucket::stated(stated, &account.name, &locket, settings.buckets.as_ref()));
    Ok((project(account)?, stored.collect::<Result<_, Error>>()?))
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Component;

    wit_bindgen::generate!({
        path: ["../../../crates/locket/wit", "world.wit"],
        world: "locket:google-cloud-component/google-cloud",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:infrastructure/types@4.0.0": ::locket::schema::provider::types,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
        },
    });

    export!(Component with_types_in self);
}
