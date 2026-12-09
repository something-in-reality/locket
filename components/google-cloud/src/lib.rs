//! `google-cloud`: makes machines and buckets in a Google Cloud project, and reads what it cost.
//!
//! It exports `locket:machine/provider`, `locket:bucket/provider` and `locket:cost/provider`. It
//! reaches Google's APIs through `wasi:http/client`, granted [`HOSTS`] alone, as the service
//! account whose JSON key its setting [`TOKEN`] holds, with Compute Admin and Storage Admin in
//! its account's project; it takes the account's access token for each request. A project's cost
//! is read from the export to BigQuery its file names. Its account is its one setting whose name
//! ends [`ACCOUNT`], `<project>.toml`, which holds the account's file and names the project. A machine's
//! image is a file of the directory its setting [`IMAGES`](provider::image::IMAGES) names, which
//! its `wasi:filesystem` grant reads.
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
//! at its first boot. An image is imported through a staging bucket, `<project>-<locket>-<host>`, deleted once
//! the instance is made. Its ports are admitted from anywhere by its firewall rule,
//! `<locket>-<host>`. A bucket is a Cloud Storage bucket. What
//! the provider makes is labelled `locket` with the locket's id in z-base-32, its setting
//! `locket-id`, or carries the locket's [mark](provider::mark) as its description: what carries
//! it is what a plan holds, and a stated name the project holds without it is refused.

use bindings::exports::locket::bucket::provider::Guest as Buckets;
use bindings::exports::locket::cost::provider::Guest as Costs;
use bindings::exports::locket::machine::provider::Guest as Machines;
use locket::component::types;
use locket::config::store;
use locket::schema::provider::cost::Month;
use locket::schema::provider::{bucket as buckets, machine as machines};
use locket::schema::{Error, Result};
use locket::setting;
use provider::Account;
use provider::image::IMAGES;

use crate::client::Client;
use crate::machine::Locket;
use crate::project::Project;

mod archive;
mod auth;
mod bucket;
mod client;
mod cost;
mod machine;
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

/// The end of the name of an account's setting, `<project>.toml`, which holds its file.
pub const ACCOUNT: &str = ".toml";

/// The component: it exports `locket:machine/provider`, `locket:bucket/provider` and
/// `locket:cost/provider`.
struct Component;

impl Costs for Component {
    async fn cost(
        account: String,
        settings: String,
    ) -> std::result::Result<Option<Vec<Month>>, types::Error> {
        let file: cost::File = settings.parse()?;
        let client = Client::new(account.clone(), auth::key(&setting::<String>(TOKEN)?)?);
        Ok(cost::cost(&client, &account, &file).await?)
    }
}

impl Machines for Component {
    async fn plan(
        stated: Vec<machines::Machine>,
    ) -> std::result::Result<Vec<machines::Change>, types::Error> {
        Ok(Account::<machines::Machine>::plan(&project()?, stated).await?)
    }

    async fn apply(
        changes: Vec<machines::Change>,
    ) -> std::result::Result<Vec<machines::Outcome>, types::Error> {
        Ok(provider::apply::<machines::Machine>(&project()?, changes).await?)
    }

    async fn machines() -> std::result::Result<Vec<machines::Machine>, types::Error> {
        Ok(project()?.machines().await?)
    }
}

impl Buckets for Component {
    async fn plan(
        stated: Vec<buckets::Bucket>,
    ) -> std::result::Result<Vec<buckets::Change>, types::Error> {
        Ok(Account::<buckets::Bucket>::plan(&project()?, stated).await?)
    }

    async fn apply(
        changes: Vec<buckets::Change>,
    ) -> std::result::Result<Vec<buckets::Outcome>, types::Error> {
        Ok(provider::apply::<buckets::Bucket>(&project()?, changes).await?)
    }
}

/// Returns the project the settings name.
fn project() -> Result<Project> {
    let key = auth::key(&setting::<String>(TOKEN)?)?;
    let locket = Locket {
        name: setting(locket::schema::setting::LOCKET)?,
        id: setting(locket::schema::setting::LOCKET_ID)?,
    };
    Ok(Project::new(
        account(store::get_all()?)?,
        key,
        locket,
        setting(IMAGES)?,
    ))
}

/// Returns the id of the project of `settings`: the stem of the name of its one account's
/// setting, `<project>.toml`.
///
/// # Errors
///
/// [`Error::Reject`] where the settings hold no account, or more than one.
fn account(settings: Vec<(String, String)>) -> Result<String> {
    let mut accounts = settings
        .into_iter()
        .filter_map(|(name, _)| Some(name.strip_suffix(ACCOUNT)?.to_owned()));
    match (accounts.next(), accounts.next()) {
        (Some(project), None) => Ok(project),
        (None, _) => Err(Error::Reject("no account of google cloud".into())),
        (Some(_), Some(_)) => Err(Error::Reject(
            "more than one account of google cloud".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns settings of the names `names`.
    fn settings(names: &[&str]) -> Vec<(String, String)> {
        names
            .iter()
            .map(|&name| (name.into(), String::new()))
            .collect()
    }

    // The project is the stem of the one setting of an account; none, or several, is refused.
    #[test]
    fn the_project_is_the_one_account() {
        assert_eq!(
            account(settings(&["token", "acme-prod.toml", "locket"])),
            Ok("acme-prod".into())
        );
        assert!(matches!(
            account(settings(&["token"])),
            Err(Error::Reject(_))
        ));
        assert!(matches!(
            account(settings(&["a.toml", "b.toml"])),
            Err(Error::Reject(_))
        ));
    }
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
