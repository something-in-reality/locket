//! [`open`]: the accounts of a declaration, each read as its provider's grammar and opened, with
//! what the locket's evaluated hosts declare of them.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, anyhow};
use declaration::dns::{Content, Records};
use declaration::google_cloud::Architecture;
use declaration::{Host, Locket, Machine, Requirements};
use identity::{Name, Root, Seed};
use nix::Platform;
use provision::google_cloud;

/// The locket's hosts, evaluated: the locket, the records the `locket.dns` of its
/// `[locket] modules` states, and what each of its hosts requires of the accounts, by name.
#[derive(Debug, Clone, Copy)]
pub(in crate::deploy) struct Evaluated<'a> {
    /// The locket.
    pub(in crate::deploy) locket: &'a Locket,
    /// The records its modules state.
    pub(in crate::deploy) records: &'a Records,
    /// What each host requires.
    pub(in crate::deploy) requirements: &'a BTreeMap<Name, Requirements>,
}

/// Reads the accounts `accounts/` declares in the declaration `infrastructure`, and opens each
/// provider's client, its token opened under `root`, with `images`, if given, as the disks of
/// the cloud hosts. The hosts of `evaluated` declare their Google Cloud projects' objects and
/// the records of the zones; without them no project or zone is read ([`provision::open`]).
///
/// # Errors
///
/// - [`declaration::Error`] if `accounts/` cannot be read or holds what its layout does not name,
///   or a host's requirements break the locket's gateway.
/// - [`provision::Error`] if an account breaks its provider's grammar.
/// - A cloud host without its requirements evaluated.
pub(super) fn open<'a>(
    infrastructure: &Path,
    root: &Seed<Root>,
    evaluated: Option<Evaluated<'_>>,
    images: Option<&'a dyn provision::Images>,
) -> Result<provision::Accounts<'a>> {
    let files = declaration::accounts(infrastructure)?;
    let locket = evaluated
        .map(|evaluated| locket(infrastructure, root, evaluated))
        .transpose()?;
    let token = |provider: &str| {
        files
            .token(root, provider)
            .map_err(|error| provision::Failure::Refused(format!("{error:#}")))
    };
    Ok(provision::open(files.files(), locket, token, images)?)
}

/// Returns the locket of `evaluated` as its accounts read it: its name, its id under `root` and
/// its chain's other lockets' ids, which mark what it makes; the records its modules state; and
/// each host's requirements, its instance when it is a cloud host, and the public key of each
/// signing key its DKIM records name and of its P-256 key of each bucket it writes to, derived
/// from the host's seed.
///
/// # Errors
///
/// A host's requirements breaking the locket's gateway, the chain's lockets failing to read, or
/// a cloud host without its requirements evaluated.
fn locket(
    infrastructure: &Path,
    root: &Seed<Root>,
    evaluated: Evaluated<'_>,
) -> Result<provision::Locket> {
    let Evaluated {
        locket,
        records,
        requirements,
    } = evaluated;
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
    let mut hosts = BTreeMap::new();
    for host in locket.hosts() {
        let name = host.name();
        let required = requirements.get(name);
        let cloud = match required {
            Some(required) => cloud(locket, host, required),
            None if matches!(host.machine(), Machine::Cloud(_)) => {
                return Err(anyhow!("cloud host `{name}` has no requirements evaluated"));
            }
            None => None,
        };
        let required = required.cloned().unwrap_or_default();
        let seed = root.child(locket.name()).child(name);
        let dkim = (required.dns.values().flatten())
            .filter_map(|record| match &record.content {
                Content::Dkim(key) => Some(key.clone()),
                Content::Text(_) => None,
            })
            .map(|key| {
                let public = seed.ed25519_key(key.as_str()).verifying_key().to_bytes();
                (key, public)
            })
            .collect();
        let buckets = (required.buckets.keys())
            .map(|bucket| {
                let public = *seed.p256_key(bucket.as_str()).verifying_key();
                (bucket.clone(), public)
            })
            .collect();
        let host = provision::Host {
            requirements: required,
            cloud,
            dkim,
            buckets,
        };
        hosts.insert(name.clone(), host);
    }
    Ok(provision::Locket {
        owner,
        records: records.clone(),
        hosts,
    })
}

/// Returns `host` of `locket` as its Google Cloud project's objects derive it, if it is a cloud
/// host: its firewall admits the ports `required` names, it is a store host when the locket's
/// bucket backs its blob store, and its disk is snapshotted and restored as it states.
fn cloud(locket: &Locket, host: &Host, required: &Requirements) -> Option<google_cloud::Host> {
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
        ports: required.ports.iter().copied().collect(),
        store: locket.bucket(host).is_some(),
        snapshots: cloud.snapshots(),
        restore: cloud.restore().cloned(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    /// A locket `dev` whose `[locket]` table, roles and hosts are `locket`, `roles` and `hosts`,
    /// in a declaration whose google-cloud project `acme-infra` is declared.
    fn declare(dir: &Path, locket: &str, roles: &str, hosts: &str) {
        let manifest = format!(
            "[locket]\nnixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
             state-version = {{ nixos = \"26.11\" }}\n{locket}\n[roles]\n{roles}\n{hosts}"
        );
        fs_err::create_dir_all(dir.join("chain")).expect("chain/");
        fs_err::write(dir.join("chain/dev.toml"), manifest).expect("the locket's file");
        let projects = dir.join("accounts/google-cloud");
        fs_err::create_dir_all(&projects).expect("the provider");
        fs_err::write(projects.join("acme-infra.toml"), "number = 123456789012")
            .expect("the project");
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

    /// Returns the locket of `dir` as its accounts read it, its hosts requiring `requirements`.
    fn read(
        dir: &Path,
        root: &Seed<Root>,
        requirements: &BTreeMap<Name, Requirements>,
    ) -> Result<provision::Locket> {
        let locket = Locket::open(dir.join("chain/dev.toml"), root).expect("the locket");
        let records = Records::new();
        let evaluated = Evaluated {
            locket: &locket,
            records: &records,
            requirements,
        };
        super::locket(dir, root, evaluated)
    }

    // Once evaluated, a cloud host is its project's, its firewall admitting the ports its
    // system's firewall admits, and a bucket it writes to is verified by the public key of the
    // P-256 key its seed derives of the bucket's name; a cloud host without requirements is
    // refused.
    #[test]
    fn a_cloud_host_is_its_projects() {
        let dir = tempfile::tempdir().expect("a directory");
        declare(dir.path(), "", "store = [\"forge\"]", FORGE);
        let root = known_root(dir.path());
        let requirements = BTreeMap::from([(
            name("forge"),
            Requirements {
                ports: BTreeSet::from(["443/tcp".parse().expect("a port")]),
                buckets: BTreeMap::from([(
                    name("backup"),
                    serde_json::from_value(
                        serde_json::json!({ "project": "acme-infra", "every": "1d" }),
                    )
                    .expect("a bucket"),
                )]),
                ..Requirements::default()
            },
        )]);
        let locket = read(dir.path(), &root, &requirements).expect("the locket");
        let cloud = locket.hosts[&name("forge")]
            .cloud
            .as_ref()
            .expect("a cloud host");
        assert_eq!(cloud.project, "acme-infra");
        assert_eq!(cloud.ports, ["443/tcp".parse().expect("a port")]);
        let seed = root.child(&name("dev")).child(&name("forge"));
        assert_eq!(
            locket.hosts[&name("forge")].buckets,
            BTreeMap::from([(name("backup"), *seed.p256_key("backup").verifying_key())])
        );
        let refused = read(dir.path(), &root, &BTreeMap::new()).expect_err("no requirements");
        assert!(
            refused.to_string().contains("no requirements"),
            "{refused:?}"
        );
    }

    // A store host on Google Cloud is the bucket's only when `[locket] bucket` names its
    // project.
    #[test]
    fn the_bucket_is_declared_by_the_lockets_file() {
        let root_dir = tempfile::tempdir().expect("a directory");
        let root = known_root(root_dir.path());
        let store = |locket: &str| {
            let dir = tempfile::tempdir().expect("a directory");
            declare(dir.path(), locket, "store = [\"forge\"]", FORGE);
            let requirements = BTreeMap::from([(name("forge"), Requirements::default())]);
            let locket = read(dir.path(), &root, &requirements).expect("the locket");
            locket.hosts[&name("forge")]
                .cloud
                .as_ref()
                .expect("a cloud host")
                .store
        };
        assert!(!store(""));
        assert!(store("bucket = { project = \"acme-infra\" }"));
    }
}
