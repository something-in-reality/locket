//! [`open`]: the accounts of a declaration, opened: each provider's client, with the resources the
//! locket's hosts declare.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, anyhow};
use declaration::dns::{Content, Domain, Records};
use declaration::google_cloud::{Architecture, Port};
use declaration::{Host, Locket, Machine, Requirements};
use identity::{Name, Root, Seed};
use nix::Platform;
use protocol::process::RekeyedSecret;
use provision::resend::Key;
use provision::{Keys, google_cloud};
use secrecy::SecretString;

/// The locket's hosts, which declare resources of the accounts, as [`open`] reads them
/// beside `accounts/`.
#[derive(Debug, Clone, Copy)]
pub(in crate::deploy) enum Hosts<'a> {
    /// No locket: `accounts/` alone.
    Absent,
    /// A locket whose hosts did not evaluate: no project or zone, whose resources its hosts
    /// declare, is read.
    Unevaluated,
    /// A locket, evaluated.
    Evaluated {
        /// The locket.
        locket: &'a Locket,
        /// The records the `locket.dns` of its `[locket] modules` states.
        records: &'a Records,
        /// What each of its hosts requires of the accounts, by name.
        requirements: &'a BTreeMap<Name, Requirements>,
        /// The Resend domains each host's previous system sent from, each with its key rekeyed
        /// for the host.
        previous: &'a Previous,
    },
}

/// The Resend domains each host's previous system sent from, by host, each with the key it was
/// managed with, rekeyed for the host.
pub(in crate::deploy) type Previous = BTreeMap<Name, BTreeMap<Domain, RekeyedSecret>>;

/// Reads the accounts `accounts/` declares in the declaration `infrastructure`, and opens each
/// provider's client, its token opened under `root`.
///
/// The cloud hosts of `hosts`, once evaluated, declare their Google Cloud projects' resources,
/// each project read as the locket's alone, with `images`, if given,
/// as their disks, and each host's firewall rule admitting the ports its requirements name;
/// otherwise no project is read. The records its `[locket] modules` state and its hosts'
/// requirements derive records of the zones, each zone's client reading the records the locket
/// marks, and the Resend domains they send from,
/// each managed with the key a host names, opened with the host's seed
/// ([`provision::Declared::with_requirements`]); a domain only a previous system sent from is
/// managed with its key as that system holds it, and is not seen where that key does not open.
/// A locket that did not evaluate reads no zone.
///
/// # Errors
///
/// - [`declaration::Error`] if `accounts/` cannot be read or holds what its layout does not name,
///   or a host's requirements break the locket's gateway or name a key that does not open.
/// - [`provision::Error`] if an account breaks its provider's grammar, a cloud host names an
///   undeclared project, or a host's requirements conflict with a zone or another host's.
pub(super) fn open<'a>(
    infrastructure: &Path,
    root: &Seed<Root>,
    hosts: Hosts<'_>,
    images: Option<&'a dyn provision::Images>,
) -> Result<provision::Accounts<'a>> {
    let files = declaration::accounts(infrastructure)?;
    let mut declared = provision::Declared::new(files.files())?;
    match hosts {
        Hosts::Evaluated {
            locket,
            records,
            requirements,
            previous,
        } => {
            declaration::public(locket, requirements)?;
            let chain = declaration::lockets(infrastructure)?
                .into_keys()
                .filter(|name| name != locket.name())
                .map(|name| root.child(&name).id().to_z32())
                .collect();
            let owner = google_cloud::Locket {
                name: locket.name().to_string(),
                id: locket.id().to_z32(),
                chain,
            };
            let cloud_hosts = locket
                .hosts()
                .filter(|host| matches!(host.machine(), Machine::Cloud(_)))
                .map(|host| {
                    let required = requirements.get(host.name()).ok_or_else(|| {
                        anyhow!("cloud host `{}` has no requirements evaluated", host.name())
                    })?;
                    let store = locket.bucket(host).is_some();
                    Ok(cloud(host, required.ports.iter().copied(), store))
                })
                .collect::<Result<Vec<_>>>()?;
            declared = declared
                .with_hosts(&owner, cloud_hosts.into_iter().flatten())?
                .with_requirements(
                    &owner,
                    records,
                    requirements,
                    &keys(root, locket, requirements, previous)?,
                )?;
        }
        Hosts::Unevaluated => declared = declared.unevaluated(),
        Hosts::Absent => {}
    }
    Ok(declared.open(|provider| files.token(root, provider), images))
}

/// Returns the keys of `locket`'s hosts with each host's seed under `root`: each Resend key a
/// host's `requirements` name, the sealed secret of one module it lists, opened; each domain a
/// host's `previous` system sent from whose key opens; and the public key of each signing key a
/// host's DKIM record names.
///
/// # Errors
///
/// A key a host names that is no secret it may read, or does not open as text.
fn keys(
    root: &Seed<Root>,
    locket: &Locket,
    requirements: &BTreeMap<Name, Requirements>,
    previous: &Previous,
) -> Result<Keys> {
    let seed = |host: &Name| root.child(locket.name()).child(host);
    let opened = |host: &Name, secret: &RekeyedSecret| opened(root, locket, host, secret);
    let mut keys = Keys::default();
    for (host, required) in requirements {
        for (domain, sender) in &required.resend {
            let name = &sender.key;
            let secret = locket
                .host(host)?
                .secrets()
                .services
                .get(name)
                .ok_or_else(|| {
                    anyhow!(
                        "Resend key `{name}` of host `{host}` for `{domain}` not found in any \
                         module of the host; seal it with \
                         `locket seal modules/<module>/<part>/secrets/{name}.secret`"
                    )
                })?;
            let key = opened(host, secret).ok_or_else(|| {
                anyhow!("Resend key `{name}` of host `{host}` does not open as text")
            })?;
            keys.named.insert((host.clone(), name.clone()), key);
        }
    }
    for (host, required) in requirements {
        let records = required.dns.values().flatten();
        for record in records {
            if let Content::Dkim(name) = &record.content {
                let public = seed(host).ed25519_key(name.as_str()).verifying_key();
                keys.dkim
                    .insert((host.clone(), name.clone()), public.to_bytes());
            }
        }
    }
    for (host, domains) in previous {
        for (domain, secret) in domains {
            if let Some(key) = opened(host, secret) {
                keys.previous.insert(domain.clone(), key);
            }
        }
    }
    Ok(keys)
}

/// Returns the Resend key `secret`, rekeyed for `locket`'s host `host`, opened with the host's
/// seed under `root` as text; none when it does not open.
fn opened(root: &Seed<Root>, locket: &Locket, host: &Name, secret: &RekeyedSecret) -> Option<Key> {
    let seed = root.child(locket.name()).child(host);
    let text = String::from_utf8(secret.open(&seed).ok()?.to_vec()).ok()?;
    Some(Key(SecretString::from(text.trim().to_owned())))
}

/// Returns each Resend domain of `previous` whose key does not open for its host of `locket`
/// under `root`, by host: [`open`] does not see the domain, which stays at Resend.
#[must_use]
pub(in crate::deploy) fn unopened(
    root: &Seed<Root>,
    locket: &Locket,
    previous: &Previous,
) -> Vec<(Name, Domain)> {
    previous
        .iter()
        .flat_map(|(host, domains)| domains.iter().map(move |domain| (host, domain)))
        .filter(|(host, (_, secret))| opened(root, locket, host, secret).is_none())
        .map(|(host, (domain, _))| (host.clone(), domain.clone()))
        .collect()
}

/// Returns `host` as its Google Cloud project's resources derive it, if it is a cloud host; its
/// firewall admits `ports`, those its system's firewall admits, and `store` says its project's
/// bucket backs its blob store.
fn cloud(
    host: &Host,
    ports: impl IntoIterator<Item = Port>,
    store: bool,
) -> Option<google_cloud::Host> {
    let Machine::Cloud(cloud) = host.machine() else {
        return None;
    };
    let architecture = match host.platform() {
        Platform::Aarch64Linux | Platform::Aarch64Darwin => Architecture::Arm64,
        Platform::X86_64Linux | Platform::X86_64Darwin => Architecture::X86_64,
    };
    Some(google_cloud::Host {
        name: host.name().to_string(),
        project: cloud.project().to_owned(),
        zone: cloud.zone().clone(),
        machine_type: cloud.machine_type().to_owned(),
        disk: cloud.disk(),
        architecture,
        ports: ports.into_iter().collect(),
        store,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    /// A locket `dev` whose `[locket]` table, roles and hosts are `locket`, `roles` and `hosts`, in a declaration
    /// whose google-cloud project `acme-infra` is declared.
    fn declare(dir: &Path, locket: &str, roles: &str, hosts: &str) {
        let manifest = format!(
            "[locket]\nnixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
             state-version = {{ nixos = \"26.11\" }}\n{locket}\n[roles]\n{roles}\n{hosts}"
        );
        fs_err::create_dir_all(dir.join("chain")).expect("chain/");
        fs_err::write(dir.join("chain/dev.toml"), manifest).expect("the locket's file");
        let projects = dir.join("accounts/google-cloud");
        fs_err::create_dir_all(&projects).expect("the provider");
        fs_err::write(projects.join("acme-infra.toml"), "").expect("the project");
    }

    /// The cloud host `forge`, in project `acme-infra`.
    const FORGE: &str = "[hosts.forge]\nsystem = { project = \"acme-infra\", \
        zone = \"us-central1-a\", machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n";

    /// The known-answer root: the bytes 0 to 31.
    fn known_root(dir: &Path) -> Seed<Root> {
        let seed = dir.join("root.seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&seed, hex).expect("the known-answer seed");
        Seed::read(&seed).expect("the seed")
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    /// Returns what the plan of the accounts of `dir` could not read, as `<subject>: <why>`, its
    /// Google Cloud projects' resources declared by `hosts`.
    async fn unread(dir: &Path, root: &Seed<Root>, hosts: Hosts<'_>) -> Vec<String> {
        let accounts = open(dir, root, hosts, None).expect("the accounts");
        let plan = accounts.plan().await;
        plan.unread()
            .iter()
            .map(|(subject, why)| format!("{subject}: {}", why.message()))
            .collect()
    }

    // Once evaluated, a cloud host declares its project's resources beside the accounts of
    // `accounts/`, its firewall rule admitting the ports its system's firewall admits: a project
    // its hosts name is read, here unread for its missing token; without the locket, or with one
    // not evaluated, it is not read; a cloud host without requirements is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn cloud_hosts_declare_their_projects_resources() {
        let dir = tempfile::tempdir().expect("a directory");
        declare(dir.path(), "", "store = [\"forge\"]", FORGE);
        let root = known_root(dir.path());
        let locket = Locket::open(dir.path().join("chain/dev.toml"), &root).expect("the locket");
        let requirements = BTreeMap::from([(
            name("forge"),
            Requirements {
                ports: BTreeSet::from(["443/tcp".parse().expect("a port")]),
                ..Requirements::default()
            },
        )]);
        let (records, previous) = (Records::new(), BTreeMap::new());
        let evaluated = Hosts::Evaluated {
            locket: &locket,
            records: &records,
            requirements: &requirements,
            previous: &previous,
        };
        let accounts = open(dir.path(), &root, evaluated, None).expect("the accounts");
        let firewall = accounts
            .declared()
            .resources()
            .iter()
            .find(|(resource, _)| resource.to_string() == "google-cloud/acme-infra/firewall/forge")
            .map(|(_, fields)| fields["allowed"].clone());
        assert_eq!(firewall, Some(serde_json::json!(["tcp:443"])));

        assert_eq!(
            unread(dir.path(), &root, evaluated).await,
            [
                "google-cloud: secret `accounts/google-cloud/token.secret` not found; seal it \
                 with `locket seal accounts/google-cloud/token.secret`"
            ]
        );
        for hosts in [Hosts::Absent, Hosts::Unevaluated] {
            assert_eq!(
                unread(dir.path(), &root, hosts).await,
                ["google-cloud: not read: its resources derive from the locket's hosts"]
            );
        }

        let refused = open(
            dir.path(),
            &root,
            Hosts::Evaluated {
                locket: &locket,
                records: &records,
                requirements: &BTreeMap::new(),
                previous: &previous,
            },
            None,
        )
        .expect_err("a cloud host without requirements");
        assert!(
            refused.to_string().contains("no requirements"),
            "{refused:?}"
        );
    }

    // A store host on Google Cloud declares the bucket and its service account only when
    // `[locket] bucket` names its project; without the key its project holds neither, and its
    // instance runs as no service account.
    #[test]
    fn the_bucket_is_declared_by_the_lockets_file() {
        let root_dir = tempfile::tempdir().expect("a directory");
        let root = known_root(root_dir.path());
        let declared = |locket: &str| {
            let dir = tempfile::tempdir().expect("a directory");
            declare(dir.path(), locket, "store = [\"forge\"]", FORGE);
            let declaration =
                Locket::open(dir.path().join("chain/dev.toml"), &root).expect("the locket");
            let requirements = BTreeMap::from([(name("forge"), Requirements::default())]);
            let (records, previous) = (Records::new(), BTreeMap::new());
            let evaluated = Hosts::Evaluated {
                locket: &declaration,
                records: &records,
                requirements: &requirements,
                previous: &previous,
            };
            let accounts = open(dir.path(), &root, evaluated, None).expect("the accounts");
            let resources = accounts.declared().resources().clone();
            let bucket = ["bucket", "service_account"].map(|kind| {
                resources.keys().any(|resource| {
                    resource.to_string() == format!("google-cloud/acme-infra/{kind}")
                })
            });
            let (_, instance) = resources
                .iter()
                .find(|(resource, _)| {
                    resource.to_string() == "google-cloud/acme-infra/instance/forge"
                })
                .expect("the instance");
            let account = instance
                .get("serviceAccount")
                .and_then(serde_json::Value::as_str);
            (bucket, account.map(str::to_owned))
        };
        assert_eq!(declared(""), ([false, false], None));
        let (bucket, account) = declared("bucket = { project = \"acme-infra\" }");
        assert_eq!(bucket, [true, true]);
        assert_eq!(
            account.as_deref(),
            Some("dev-store@acme-infra.iam.gserviceaccount.com")
        );
    }
}
