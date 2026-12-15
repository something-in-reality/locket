//! `google-cloud`: creates machines and buckets in a Google Cloud project, and reads their cost.
//!
//! It exports `locket:machine/provider`, `locket:bucket/provider` and `locket:cost/provider`. Its
//! account is a project, `accounts/google-cloud/<project>.toml`, whose file names the BigQuery
//! export that cost is read from and the location where buckets are created
//! ([`File`](cost::File)). It calls Google's APIs through `wasi:http/client`, granted the hosts
//! listed in `component.toml`, as the service account whose JSON key is stored in the setting
//! [`TOKEN`]; the service account needs Compute Admin and Storage Admin in each project. It
//! obtains the service account's access token for each request. A machine's image is the stream
//! of the request that creates it.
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
//! `<locket>-<host>-boot`, with its credential written on its ESP ([`infrastructure::disk::Stamp`]).
//! The image is imported through a staging bucket, `<project>-<locket>-<host>`; the image and the
//! bucket are deleted once the instance is made, with each other image the locket labelled. Its
//! ports are admitted from anywhere by its firewall rule, `<locket>-<host>`. A host's bucket is a
//! Cloud Storage bucket, `<project>-<locket>-<host>-<name>`. What the provider makes is labelled
//! `locket` with the locket's id in z-base-32, its setting `locket-id`, or names the locket as its
//! [owner](infrastructure::owner) in its description: what carries it is what a plan holds, and a stated
//! name the project holds without it is refused.

use bindings::exports::locket::bucket::provider::Guest as Buckets;
use bindings::exports::locket::cost::provider::Guest as Costs;
use bindings::exports::locket::machine::provider::Guest as Machines;
use locket::component::types;
use locket::schema::Result;
use locket::schema::provider::bucket::{Bucket, BucketAccess};
use locket::schema::provider::cost::Month;
use locket::schema::provider::machine::{Held, Machine};
use locket::schema::provider::{Account, Change, Outcome};
use locket::setting;
use wasip3::wit_bindgen::StreamReader;

use crate::bucket::Stored;
use crate::client::Client;
use crate::cost::File;
use crate::machine::Locket;
use crate::project::{Instances, Project};

mod archive;
mod auth;
mod bucket;
mod client;
mod cost;
mod machine;
mod pool;
mod project;
mod settings;
mod wire;

/// The setting that contains the service account's key.
pub(crate) const TOKEN: &str = "token";

/// The component, which exports `locket:machine/provider`, `locket:bucket/provider` and
/// `locket:cost/provider`.
struct Component;

impl Costs for Component {
    async fn cost(account: Account) -> std::result::Result<Option<Vec<Month>>, types::Error> {
        let file: File = account.file.parse()?;
        let client = Client::new(account.name.clone(), auth::key(&setting::<String>(TOKEN)?)?);
        Ok(cost::cost(&client, &account.name, &file).await?)
    }
}

impl Machines for Component {
    async fn plan(
        account: Account,
        machines: Vec<Machine>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        Ok(infrastructure::plan::<Instances>(&project(&account)?, &machines).await?)
    }

    async fn apply(
        account: Account,
        machines: Vec<Machine>,
        consented: Change,
        image: StreamReader<u8>,
    ) -> std::result::Result<Outcome, types::Error> {
        let project = project(&account)?;
        Ok(infrastructure::apply::<Instances>(&project, &machines, &consented, image).await?)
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
/// [`Error::Reject`] if the account's file is malformed, or if it has no `buckets` and `buckets`
/// is not empty.
fn stored(account: &Account, buckets: &[Bucket]) -> Result<(Project, Vec<Stored>)> {
    let file: File = account.file.parse()?;
    let locket = locket()?;
    let stored = buckets
        .iter()
        .map(|stated| bucket::stated(stated, &account.name, &locket, file.buckets.as_ref()));
    Ok((project(account)?, stored.collect::<Result<_>>()?))
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Component;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:google-cloud-component/google-cloud",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:provider/types@1.0.0": ::locket::schema::provider,
            "locket:machine/types@1.0.0": ::locket::schema::provider::machine,
            "locket:bucket/types@1.0.0": ::locket::schema::provider::bucket,
            "locket:cost/types@1.0.0": ::locket::schema::provider::cost,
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
