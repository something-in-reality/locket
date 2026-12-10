//! `google-cloud`: makes machines and buckets in a Google Cloud project, and reads what it cost.
//!
//! It exports `locket:machine/provider`, `locket:bucket/provider` and `locket:cost/provider`. Its
//! account is a project, `accounts/google-cloud/<project>.toml`, whose file names the export to
//! BigQuery its cost is read from and where its buckets are made ([`File`](cost::File)). It
//! reaches Google's APIs through `wasi:http/client`, granted [`HOSTS`] alone, as the service
//! account whose JSON key its setting [`TOKEN`] holds, with Compute Admin and Storage Admin in
//! each project; it takes the service account's access token for each request. A machine's image
//! is a file of the directory its setting [`IMAGES`](provider::image::IMAGES) names, which its
//! `wasi:filesystem` grant reads.
//!
//! A machine is a Compute Engine instance, `<locket>-<host>`, on the locket's network,
//! `<locket>`, in auto mode with an MTU of 1500, made before the locket's first machine and
//! deleted after its last, with the static external address `<locket>-<host>` of its region,
//! reserved before it is made and released after it is deleted. Its settings are its table in
//! `locket.toml`: `zone`, `machine-type`, `disk` and `snapshots = { every, keep }`. Its boot
//! disk's snapshot schedule is the resource policy `<locket>-<host>` of its region, made after
//! the instance, attached to its boot disk, changed in place, and deleted after the instance. A
//! machine whose zone or platform changes is replaced: its instance is deleted, then made again
//! with the address of its region. Its boot disk is made from its image, which the project keeps
//! as `<locket>-<hash>`, the hash of the image file, once imported: a new one replaces each other
//! the locket keeps of its architecture, and those it keeps are deleted with its network. Its
//! credential is on a second disk, a FAT volume labelled `locket`, which the host takes it from
//! at its first boot. An image is imported through a staging bucket, `<project>-<locket>-<host>`,
//! deleted once the instance is made. Its ports are admitted from anywhere by its firewall rule,
//! `<locket>-<host>`. A host's bucket is a Cloud Storage bucket, `<project>-<locket>-<host>-<name>`.
//! What the provider makes is labelled `locket` with the locket's id in z-base-32, its setting
//! `locket-id`, or names the locket as its [owner](provider::owner) in its description: what carries
//! it is what a plan holds, and a stated name the project holds without it is refused.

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
use provider::image::IMAGES;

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

/// The hosts of Google's APIs: the ones `wasi:http/client` is granted.
pub const HOSTS: [&str; 4] = [
    "oauth2.googleapis.com",
    "compute.googleapis.com",
    "storage.googleapis.com",
    "bigquery.googleapis.com",
];

/// The setting that holds the service account's key.
pub const TOKEN: &str = "token";

/// The component: it exports `locket:machine/provider`, `locket:bucket/provider` and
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
        Ok(provider::plan::<Instances>(&project(&account)?, &machines).await?)
    }

    async fn apply(
        account: Account,
        machines: Vec<Machine>,
        consented: Vec<Change>,
    ) -> std::result::Result<Vec<Outcome>, types::Error> {
        let project = project(&account)?;
        Ok(provider::apply::<Instances>(&project, &machines, &consented).await?)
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
        let mut changes = provider::plan::<project::Buckets>(&project, &stored).await?;
        changes.extend(provider::plan::<pool::Pools>(&project, &pools).await?);
        changes.extend(provider::plan::<pool::Bindings>(&project, &bindings).await?);
        Ok(changes)
    }

    async fn apply(
        account: Account,
        buckets: Vec<Bucket>,
        consented: Vec<Change>,
    ) -> std::result::Result<Vec<Outcome>, types::Error> {
        let (project, stored) = stored(&account, &buckets)?;
        let pools = pool::stated(&buckets, &locket()?)?;
        let bindings = pool::bindings(&buckets, &stored);
        let of = |kind: &str| -> Vec<Change> {
            let consented = consented.iter();
            consented
                .filter(|change| change.resource().kind == kind)
                .cloned()
                .collect()
        };
        let mut outcomes = provider::apply::<project::Buckets>(
            &project,
            &stored,
            &of(locket::schema::provider::bucket::KIND),
        )
        .await?;
        outcomes.extend(provider::apply::<pool::Pools>(&project, &pools, &of(pool::POOL)).await?);
        outcomes.extend(
            provider::apply::<pool::Bindings>(&project, &bindings, &of(pool::BINDING)).await?,
        );
        Ok(outcomes)
    }

    async fn access(
        account: Account,
        buckets: Vec<Bucket>,
    ) -> std::result::Result<Vec<BucketAccess>, types::Error> {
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

/// Returns the locket the settings name.
fn locket() -> Result<Locket> {
    Ok(Locket {
        name: setting(locket::schema::setting::LOCKET)?,
        id: setting(locket::schema::setting::LOCKET_ID)?,
    })
}

/// Returns the project `account`, reached as the service account the settings hold.
fn project(account: &Account) -> Result<Project> {
    let key = auth::key(&setting::<String>(TOKEN)?)?;
    Ok(Project::new(
        account.name.clone(),
        key,
        locket()?,
        setting(IMAGES)?,
    ))
}

/// Returns the project `account`, and the Cloud Storage bucket each of `buckets` is in it.
///
/// # Errors
///
/// [`Error::Reject`] where its file is out of its grammar, or states no `buckets` and `buckets`
/// is not empty.
fn stored(account: &Account, buckets: &[Bucket]) -> Result<(Project, Vec<Stored>)> {
    let file: File = account.file.parse()?;
    let locket = locket()?;
    let stored = buckets
        .iter()
        .map(|stated| bucket::stated(stated, &account.name, &locket, file.buckets.as_ref()));
    Ok((project(account)?, stored.collect::<Result<_>>()?))
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Component`].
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
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
