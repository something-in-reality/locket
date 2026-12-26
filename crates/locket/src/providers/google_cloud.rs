//! The storage of the log, and the machines of the hosts.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use http::Method;
use locket_core::{Connected, HostName, Key, Log, Switched};
use locket_runtime::Outside;
use object_store::gcp::GoogleCloudStorageBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use super::Account;
use crate::{deploy::Locket, key};

/// A project of Google Cloud, as `flake.nix` declares it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GoogleCloud {
    pub(super) project: String,
    pub(super) zone: String,
    /// The image of a new machine, such as `projects/example/global/images/locket`.
    pub(super) image: String,
    /// The machine types of the hosts.
    pub(super) machines: BTreeMap<HostName, String>,
}

/// Returns a token for an hour, signed with the key of a service account.
pub(super) async fn token(key: &str) -> Result<String> {
    let of = GoogleCloudStorageBuilder::new().with_bucket_name("any").with_service_account_key(key);
    Ok(of.build()?.credentials().get_credential().await?.bearer.clone())
}

/// Makes what is missing in a project. It deletes and replaces nothing.
pub(super) async fn apply(
    account: &Account<impl Outside>,
    GoogleCloud { project, zone, image, machines }: &GoogleCloud,
    Locket { key, declared: of, log }: &Locket<impl Log>,
) -> Result<()> {
    let region = zone.rsplit_once('-').context("`google-cloud.zone` is not a zone")?.0;
    let compute = format!("https://compute.googleapis.com/compute/v1/projects/{project}");

    // The machines use the storage as this service account, and need no key.
    let accounts = format!("https://iam.googleapis.com/v1/projects/{project}/serviceAccounts");
    let email = format!("locket@{project}.iam.gserviceaccount.com");
    account.make(&accounts, &email, &json!({ "accountId": "locket" })).await?;
    let mut is_first = false;
    if let Some(bucket) = of.log.storage.strip_prefix("gs://").and_then(|it| it.split('/').next()) {
        let buckets = "https://storage.googleapis.com/storage/v1/b";
        let body = json!({ "name": bucket, "location": region,
            "iamConfiguration": { "uniformBucketLevelAccess": { "enabled": true } } });
        account.make(&format!("{buckets}?project={project}"), bucket, &body).await?;
        // The present policy with one more binding. Its `etag` makes a change in between an error.
        let url = format!("{buckets}/{bucket}/iam");
        let mut policy = account.get(&format!("{url}?optionsRequestedPolicyVersion=3")).await?;
        let mut bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
        let role = "roles/storage.objectUser";
        let member = json!(format!("serviceAccount:{email}"));
        let has_member =
            |it: &Value| it["members"].as_array().is_some_and(|all| all.contains(&member));
        if !bindings.iter().any(|it| it["role"] == role && has_member(it)) {
            bindings.push(json!({ "role": role, "members": [&member] }));
            policy["bindings"] = bindings.into();
            account.change(&format!("+ {member} of {bucket}"), Method::PUT, &url, &policy).await?;
        }
        let objects = account.get(&format!("{buckets}/{bucket}/o?maxResults=1")).await?;
        is_first = objects["items"][0].is_null() && objects["nextPageToken"].is_null();
    }
    // The firewall of the host decides, as on every other machine.
    let body = json!({ "name": "locket", "targetTags": ["locket"],
        "allowed": [{ "IPProtocol": "all" }] });
    account.make(&format!("{compute}/global/firewalls"), "locket", &body).await?;

    let find = async |kind: &str, name: &str| {
        let all = account.get(&format!("{compute}/aggregated/{kind}?filter=name%3D{name}")).await?;
        let mut all = all["items"].as_object().into_iter().flatten();
        anyhow::Ok(all.find_map(|(_, it)| it[kind].get(0)).cloned().unwrap_or_default())
    };
    // The log answers only when its host has a machine.
    let mut machines: Vec<_> = machines.iter().collect();
    machines.sort_by_key(|(name, _)| !of.log.hosts.contains(name));
    for (name, ty) in machines {
        let host = &name.to_string();
        let machine_type = format!("zones/{zone}/machineTypes/{ty}");
        // r[provider.identity] Without an object in its storage, the log has never been opened, and no host has a machine.
        // An address without a machine is that of one that Locket has made and the user has deleted.
        let present = find("instances", host).await?;
        let now = present["machineType"].as_str().unwrap_or(&machine_type);
        ensure!(now.ends_with(&machine_type), "`{host}` is `{now}`: declare it so, or change it");
        if present.is_null() && !is_first && find("addresses", host).await?["status"] != "RESERVED"
        {
            let keys = [Key::of::<Connected>(host), Key::of::<Switched>(host)];
            let is_known =
                of.log.hosts.contains(name) || !log.read(&keys, None).await.events.is_empty();
            ensure!(!is_known, "`{host}` has a machine elsewhere: declare none in this project");
        }
        let addresses = format!("{compute}/regions/{region}/addresses");
        let address = account.make(&addresses, host, &json!({ "name": host })).await?;
        let scope = "https://www.googleapis.com/auth/devstorage.read_write";
        let body = json!({ "name": host, "machineType": machine_type, "deletionProtection": true,
            "disks": [{ "boot": true, "initializeParams": { "sourceImage": image } }],
            "networkInterfaces": [{ "network": "global/networks/default",
                "accessConfigs": [{ "type": "ONE_TO_ONE_NAT", "natIP": address["address"] }] }],
            "serviceAccounts": [{ "email": email, "scopes": [scope] }], "tags": { "items": ["locket"] },
            "metadata": { "items": [{ "key": "locket", "value": key::credential(name.clone(), of, key)? }] } });
        account.make(&format!("{compute}/zones/{zone}/instances"), host, &body).await?;
    }
    Ok(())
}
