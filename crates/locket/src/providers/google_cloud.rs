//! The storage of the log, and the machines of the hosts.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use locket_core::HostName;
use object_store::gcp::GoogleCloudStorageBuilder;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Account, Send};

/// A project of Google Cloud, as `flake.nix` declares it.
#[derive(Deserialize)]
pub(crate) struct GoogleCloud {
    pub(crate) project: String,
    pub(crate) zone: String,
    /// The image of a new machine, such as `projects/example/global/images/locket`.
    pub(crate) image: String,
    /// The machine types of the hosts.
    pub(crate) machines: BTreeMap<HostName, String>,
}

/// Returns a token for an hour, signed with the key of a service account.
pub(crate) async fn token(key: &str) -> Result<String> {
    let storage = GoogleCloudStorageBuilder::new().with_bucket_name("any");
    let storage = storage.with_service_account_key(key).build()?;
    Ok(storage.credentials().get_credential().await?.bearer.clone())
}

impl GoogleCloud {
    // r[provider.data]
    /// Makes what is missing, and gives each machine its type. It deletes nothing.
    pub(crate) async fn apply(
        &self,
        account: &Account<'_, impl Send>,
        storage: &str,
        credential: impl Fn(&HostName) -> Result<String>,
    ) -> Result<()> {
        let Self { project, zone, image, machines } = self;
        let region = zone.rsplit_once('-').context("`google-cloud.zone` is not a zone")?.0;
        let compute = format!("https://compute.googleapis.com/compute/v1/projects/{project}");
        let make = async |text: &str, kind: &str, body: &Value| {
            let collection = format!("{compute}/{kind}");
            let url = format!("{collection}/{}", body["name"].as_str().unwrap_or_default());
            account.make(text, &url, &collection, body).await?;
            account.get(&url).await
        };

        // The machines use the storage as this service account, and need no key.
        let accounts = format!("https://iam.googleapis.com/v1/projects/{project}/serviceAccounts");
        let email = format!("locket@{project}.iam.gserviceaccount.com");
        let url = format!("{accounts}/{email}");
        account.make(&email, &url, &accounts, &json!({ "accountId": "locket" })).await?;
        if let Some(bucket) = storage.strip_prefix("gs://").and_then(|it| it.split('/').next()) {
            let buckets = "https://storage.googleapis.com/storage/v1/b";
            let url = format!("{buckets}/{bucket}");
            let body = json!({ "name": bucket, "location": region, "iamConfiguration": {
                "uniformBucketLevelAccess": { "enabled": true },
                "publicAccessPrevention": "enforced" } });
            account.make(storage, &url, &format!("{buckets}?project={project}"), &body).await?;
            let body = json!({ "bindings": [{ "role": "roles/storage.objectUser",
                "members": [format!("serviceAccount:{email}")] }] });
            let text = format!("{storage} for {email}");
            account.set(&text, Method::PUT, &format!("{url}/iam"), &body).await?;
        }
        // The firewall of the host decides, as on every other machine.
        let body = json!({ "name": "locket", "targetTags": ["locket"],
            "allowed": [{ "IPProtocol": "all" }] });
        make("firewall: every port, for that of the host", "global/firewalls", &body).await?;

        for (host, ty) in machines {
            let addresses = format!("regions/{region}/addresses");
            let name = format!("{host}: address");
            let address = make(&name, &addresses, &json!({ "name": host })).await?;
            let machine_type = format!("zones/{zone}/machineTypes/{ty}");
            let body = json!({ "name": host, "machineType": machine_type, "deletionProtection": true,
                "disks": [{ "boot": true, "initializeParams": { "sourceImage": image } }],
                "networkInterfaces": [{ "network": "global/networks/default", "accessConfigs": [
                    { "type": "ONE_TO_ONE_NAT", "natIP": address["address"] }] }],
                "tags": { "items": ["locket"] },
                "serviceAccounts": [{ "email": email,
                    "scopes": ["https://www.googleapis.com/auth/devstorage.read_write"] }],
                "metadata": { "items": [{ "key": "locket", "value": credential(host)? }] } });
            let kind = format!("zones/{zone}/instances");
            let mut present = make(&format!("{host}: {ty}"), &kind, &body).await?;
            let is_other = |now: &str| !now.ends_with(&format!("/{ty}"));
            if present["machineType"].as_str().is_some_and(is_other) {
                present["machineType"] = machine_type.into();
                let url = format!("{compute}/{kind}/{host}?mostDisruptiveAllowedAction=RESTART");
                let text = format!("~ {host}: {ty}, restarts");
                account.change(text, Method::PUT, &url, &present).await?;
            }
        }
        Ok(())
    }
}
