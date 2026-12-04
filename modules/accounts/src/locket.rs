//! [`Locket`]: what the locket requires, mapped onto the objects of its accounts. Each kind's
//! `desired` reads it, and the plan's `satisfies` is its own.
//!
//! The mapping is the crate's table "From requirements to objects": a name becomes an address
//! record of its host's Compute Engine address in the zone that holds it, a record a record
//! there, a host's ports its instance's firewall rule, a host's bucket a Cloud Storage bucket with
//! its provider in the locket's workload identity pool. A requirement no account holds is
//! [`Unmet`]; one no account can hold as stated is refused.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Name, Root, Seed};
use p256::ecdsa::VerifyingKey;
use provider::{DomainName, Record, RecordType, Required, Requirement, Value};

use crate::cloudflare::{self, COMMENT_LENGTH};
use crate::engine::Provider as _;
use crate::error::Error;
use crate::files::Files;
use crate::google_cloud::{self, Machine, federation};
use crate::{dns, mark};

/// The kind of the machine tables this crate reads.
pub(crate) const GOOGLE_CLOUD: &str = "google-cloud";

/// What requires a record: the locket beside its hosts, or a host.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Source {
    /// The locket beside its hosts.
    Locket,
    /// A host.
    Host(Name),
}

impl Source {
    /// Returns the source of what `host` requires, the locket's for `None`.
    fn of(host: Option<&Name>) -> Source {
        host.map_or(Source::Locket, |host| Source::Host(host.clone()))
    }

    /// Returns the mark of what the source requires of the locket `owner`: `locket <id> <host>`
    /// or `locket <id>`.
    pub(crate) fn mark(&self, owner: &google_cloud::Locket) -> String {
        match self {
            Source::Locket => mark::locket(&owner.id),
            Source::Host(host) => mark::host(&owner.id, host.as_str()),
        }
    }
}

impl std::fmt::Display for Source {
    /// Writes `the locket` or ``host `<name>` ``.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Locket => f.write_str("the locket"),
            Source::Host(host) => write!(f, "host `{host}`"),
        }
    }
}

/// Why the accounts do not hold a requirement.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Unmet {
    /// No zone of `accounts/cloudflare/` holds the name or the record.
    #[error("no zone of `accounts/cloudflare/` holds it")]
    Outside,
    /// No account holds a record of the type.
    #[error("no account holds a record of type {0}")]
    Type(RecordType),
    /// An MX record's value is not `<priority> <exchange>`.
    #[error("MX value `{0}` is not `<priority> <exchange>`")]
    Mx(String),
    /// The locket beside its hosts requires a name, which resolves to a host's address.
    #[error("a name resolves to a host's address")]
    LocketName,
    /// The locket beside its hosts requires a bucket, which a host's service writes.
    #[error("a bucket is written by a host's service")]
    LocketBucket,
    /// The host's machine is not of kind `google-cloud`, whose project holds its address and
    /// its firewall.
    #[error("the machine of `{0}` is not of kind `google-cloud`")]
    NotCloud(Name),
    /// No host's machine is of kind `google-cloud`, whose project would hold the bucket.
    #[error("no host's machine is of kind `google-cloud`, whose project holds it")]
    NoCloud,
    /// The bucket's host runs in no project, and the locket's cloud hosts in several.
    #[error("the locket's hosts of kind `google-cloud` run in several projects")]
    Projects,
}

/// A record a zone holds for the locket.
#[derive(Debug, Clone)]
pub(crate) struct Stated {
    /// The zone.
    pub(crate) zone: String,
    /// What requires it.
    pub(crate) source: Source,
    /// The record, in Cloudflare's fields.
    pub(crate) record: cloudflare::Record,
}

/// A name that resolves to a host: an address record of the host's address.
#[derive(Debug, Clone)]
pub(crate) struct Named {
    /// The zone that holds the name.
    pub(crate) zone: String,
    /// The host.
    pub(crate) host: Name,
    /// The name.
    pub(crate) name: DomainName,
    /// The project that holds the host's address.
    pub(crate) project: String,
    /// The address's region.
    pub(crate) region: String,
}

/// A bucket a host's service writes.
#[derive(Debug, Clone)]
pub(crate) struct Written {
    /// The project that holds it.
    pub(crate) project: String,
    /// The host.
    pub(crate) host: Name,
    /// The bucket's name, the host's own.
    pub(crate) name: Name,
    /// The public key of the host's P-256 key of the bucket's name, which its tokens are signed
    /// with.
    pub(crate) key: VerifyingKey,
    /// The region it is created in.
    pub(crate) region: String,
    /// How often its service writes a snapshot to it, which its read notes it late against.
    pub(crate) every: Option<jiff::SignedDuration>,
}

impl Written {
    /// Returns its subject, the id of its provider in the pool: `<host>-<name>`.
    pub(crate) fn subject(&self) -> String {
        federation::subject(self.host.as_str(), self.name.as_str())
    }
}

/// What the locket requires, mapped onto the objects of its accounts.
#[derive(Debug, Clone)]
pub(crate) struct Locket {
    /// The locket's name and id, which name and mark its objects.
    pub(crate) owner: google_cloud::Locket,
    /// The records the zones hold for it.
    pub(crate) records: Vec<Stated>,
    /// The names that resolve to its hosts.
    pub(crate) names: Vec<Named>,
    /// Its hosts whose machine is of kind `google-cloud`.
    pub(crate) cloud: Vec<google_cloud::Host>,
    /// The buckets its hosts' services write.
    pub(crate) buckets: Vec<Written>,
    /// The requirements the accounts hold.
    pub(crate) satisfies: BTreeSet<Requirement>,
    /// Why the accounts do not hold each requirement they do not.
    pub(crate) unmet: BTreeMap<Requirement, Unmet>,
}

impl Locket {
    /// Maps `required` onto the accounts of `files`, each host's bucket keyed by the key `root`
    /// derives for it.
    ///
    /// # Errors
    ///
    /// [`Error::Table`] and [`Error::Project`] for a `google-cloud` table that breaks its grammar
    /// or names an undeclared project; [`Error::LocketName`], [`Error::VolumeName`] and
    /// [`Error::LongName`] for a cloud host's name Compute Engine or Cloud Storage refuses; and
    /// [`Error::Required`] for what no account can hold as stated: two hosts requiring one name,
    /// a record at another host's name, a record twice, a mark longer than Cloudflare holds, or a
    /// bucket's name Cloud Storage or IAM refuses.
    pub(crate) fn new(
        required: &Required,
        files: &Files,
        root: &Seed<Root>,
    ) -> Result<Locket, Error> {
        let owner = google_cloud::Locket {
            name: required.locket.name.to_string(),
            id: required.locket.id.to_z32(),
        };
        let mut locket = Locket {
            owner,
            records: Vec::new(),
            names: Vec::new(),
            cloud: Vec::new(),
            buckets: Vec::new(),
            satisfies: BTreeSet::new(),
            unmet: BTreeMap::new(),
        };
        let zones: Vec<&str> = (files.of(cloudflare::Cloudflare::NAME))
            .map(|(zone, _)| zone)
            .filter(|account| !cloudflare::r2::names(account))
            .collect();
        let projects: Vec<&str> = files
            .of(google_cloud::GoogleCloud::NAME)
            .map(|(project, _)| project)
            .collect();
        locket.machines(required, &projects)?;
        for requirement in required.iter() {
            let met = match &requirement {
                Requirement::Record { host, record } => {
                    locket.record(&zones, required, Source::of(host.as_ref()), record)?
                }
                Requirement::Name { host, name } => locket.name(&zones, host.as_ref(), name)?,
                Requirement::Ports { host } => locket.ports(host),
                Requirement::Bucket { host, name } => {
                    locket.bucket(root, required, host.as_ref(), name)?
                }
            };
            match met {
                Ok(()) => {
                    locket.satisfies.insert(requirement);
                }
                Err(unmet) => {
                    locket.unmet.insert(requirement, unmet);
                }
            }
        }
        Ok(locket)
    }

    /// Returns the mapping of a locket that requires nothing, as a test of the engine takes it.
    #[cfg(test)]
    pub(crate) fn empty() -> Locket {
        Locket {
            owner: google_cloud::Locket {
                name: String::from("test"),
                id: String::from("test"),
            },
            records: Vec::new(),
            names: Vec::new(),
            cloud: Vec::new(),
            buckets: Vec::new(),
            satisfies: BTreeSet::new(),
            unmet: BTreeMap::new(),
        }
    }

    /// Returns the cloud hosts of `project`.
    pub(crate) fn hosts(&self, project: &str) -> impl Iterator<Item = &google_cloud::Host> {
        self.cloud
            .iter()
            .filter(move |host| host.project == project)
    }

    /// Returns the buckets of `project`.
    pub(crate) fn written(&self, project: &str) -> impl Iterator<Item = &Written> {
        self.buckets
            .iter()
            .filter(move |bucket| bucket.project == project)
    }

    /// Reads each host's machine of kind `google-cloud`.
    fn machines(&mut self, required: &Required, projects: &[&str]) -> Result<(), Error> {
        for (name, host) in &required.hosts {
            let Some(table) = (host.machine.as_ref()).filter(|table| table.kind == GOOGLE_CLOUD)
            else {
                continue;
            };
            let machine: Machine =
                table
                    .value
                    .clone()
                    .try_into()
                    .map_err(|source| Error::Table {
                        owner: format!("host `{name}`"),
                        source,
                    })?;
            if !projects.contains(&machine.project.as_str()) {
                return Err(Error::Project {
                    owner: format!("host `{name}`"),
                    project: machine.project,
                });
            }
            if let Some(refused) = self.owner.refused(&machine.project, name.as_str()) {
                return Err(refused);
            }
            self.cloud.push(google_cloud::Host::new(host, machine));
        }
        Ok(())
    }

    /// Maps `record`, which `source` requires, onto the zone that holds it, a public key its
    /// value names as the DKIM key record of the host's key of that name.
    fn record(
        &mut self,
        zones: &[&str],
        required: &Required,
        source: Source,
        record: &Record,
    ) -> Result<Result<(), Unmet>, Error> {
        let Some(zone) = dns::zone(zones.iter().copied(), &record.name) else {
            return Ok(Err(Unmet::Outside));
        };
        let value = match (&record.value, &source) {
            (Value::Text(text), _) => text.clone(),
            (Value::PublicKey { public_key }, Source::Host(host)) => {
                let key = (required.hosts.get(host))
                    .and_then(|stated| stated.public_keys.get(public_key));
                let Some(key) = key else {
                    return Err(Error::Required(format!(
                        "record `{} {}` of host `{host}`: no public key of `{public_key}`",
                        record.kind, record.name
                    )));
                };
                cloudflare::dkim(key)
            }
            (Value::PublicKey { public_key }, Source::Locket) => {
                return Err(Error::Required(format!(
                    "record `{} {}` of the locket: the public key of `{public_key}` is a host's",
                    record.kind, record.name
                )));
            }
        };
        let record = match cloudflare::Record::new(record, &value) {
            Ok(record) => record,
            Err(why) => return Ok(Err(why)),
        };
        self.marked(&source)?;
        let stated = Stated {
            zone: zone.to_owned(),
            source,
            record,
        };
        if let Some(other) = self.records.iter().find(|other| same(other, &stated)) {
            return Err(Error::Required(if other.source == stated.source {
                format!(
                    "duplicate record `{}`: {} requires it twice",
                    stated.record, stated.source
                )
            } else {
                format!(
                    "duplicate record `{}`: {} and {} require it",
                    stated.record, other.source, stated.source
                )
            }));
        }
        if let Some(named) = (self.names.iter()).find(|named| addresses(&stated, &named.name)) {
            return Err(Error::Required(claimed(&stated, named)));
        }
        self.records.push(stated);
        Ok(Ok(()))
    }

    /// Maps `name`, which `host` requires, onto an address record of the host's address.
    fn name(
        &mut self,
        zones: &[&str],
        host: Option<&Name>,
        name: &DomainName,
    ) -> Result<Result<(), Unmet>, Error> {
        let Some(host) = host else {
            return Ok(Err(Unmet::LocketName));
        };
        let Some(zone) = dns::zone(zones.iter().copied(), name) else {
            return Ok(Err(Unmet::Outside));
        };
        let Some(cloud) = self.cloud.iter().find(|cloud| cloud.name == host.as_str()) else {
            return Ok(Err(Unmet::NotCloud(host.clone())));
        };
        if let Some(other) = self.names.iter().find(|named| named.name == *name) {
            return Err(Error::Required(format!(
                "duplicate name `{name}`: hosts `{}` and `{host}` require it",
                other.host
            )));
        }
        let named = Named {
            zone: zone.to_owned(),
            host: host.clone(),
            name: name.clone(),
            project: cloud.project.clone(),
            region: cloud.zone.region().to_owned(),
        };
        if let Some(stated) = self.records.iter().find(|stated| addresses(stated, name)) {
            return Err(Error::Required(claimed(stated, &named)));
        }
        self.marked(&Source::Host(host.clone()))?;
        self.names.push(named);
        Ok(Ok(()))
    }

    /// Maps `host`'s ports onto its instance's firewall rule.
    fn ports(&self, host: &Name) -> Result<(), Unmet> {
        match self.cloud.iter().any(|cloud| cloud.name == host.as_str()) {
            true => Ok(()),
            false => Err(Unmet::NotCloud(host.clone())),
        }
    }

    /// Maps the bucket `name`, which `host` requires, onto a bucket of the project the host's
    /// machine runs in, or else of the one project the locket's cloud hosts run in, in the
    /// region of the host, or else of the project's first cloud host.
    fn bucket(
        &mut self,
        root: &Seed<Root>,
        required: &Required,
        host: Option<&Name>,
        name: &Name,
    ) -> Result<Result<(), Unmet>, Error> {
        let Some(host) = host else {
            return Ok(Err(Unmet::LocketBucket));
        };
        let own = self.cloud.iter().find(|cloud| cloud.name == host.as_str());
        let projects: BTreeSet<&str> = (self.cloud.iter())
            .map(|cloud| cloud.project.as_str())
            .collect();
        let cloud = match (own, projects.len()) {
            (Some(own), _) => own,
            (None, 1) => &self.cloud[0],
            (None, 0) => return Ok(Err(Unmet::NoCloud)),
            (None, _) => return Ok(Err(Unmet::Projects)),
        };
        let (project, region) = (cloud.project.clone(), cloud.zone.region().to_owned());
        let stored = self.owner.stored(&project, host.as_str(), name.as_str());
        let subject = federation::subject(host.as_str(), name.as_str());
        let refused = |why: String| {
            Error::Required(format!(
                "invalid bucket `{name}` of host `{host}` in project `{project}`: {why}"
            ))
        };
        if stored.len() > google_cloud::LONGEST {
            return Err(refused(format!(
                "its name `{stored}` is longer than {} characters",
                google_cloud::LONGEST
            )));
        }
        if let Some(why) = federation::refused("provider", &subject)
            .or_else(|| federation::refused("pool", &self.owner.pool()))
        {
            return Err(refused(why));
        }
        let every = (required.hosts.get(host))
            .and_then(|stated| stated.requirements.buckets.get(name))
            .and_then(|bucket| bucket.every);
        let seed = root.child(&required.locket.name).child(host);
        let key = *seed.p256_key(name.as_str()).verifying_key();
        self.buckets.push(Written {
            project,
            host: host.clone(),
            name: name.clone(),
            key,
            region,
            every,
        });
        Ok(Ok(()))
    }

    /// Refuses the mark of what `source` requires where it is longer than Cloudflare holds.
    fn marked(&self, source: &Source) -> Result<(), Error> {
        let mark = source.mark(&self.owner);
        match mark.chars().count() > COMMENT_LENGTH {
            true => Err(Error::Required(format!(
                "mark `{mark}` of {source} is longer than Cloudflare's {COMMENT_LENGTH} characters"
            ))),
            false => Ok(()),
        }
    }
}

/// Returns whether `a` and `b` are one record: of one zone, type and name, and one content or
/// both a CNAME, the one record of its name.
fn same(a: &Stated, b: &Stated) -> bool {
    a.zone == b.zone
        && a.record.r#type == b.record.r#type
        && a.record.name == b.record.name
        && (a.record.r#type == RecordType::Cname || a.record.content == b.record.content)
}

/// Returns whether `stated` is an address or an alias at `name`, which a host's address takes.
fn addresses(stated: &Stated, name: &DomainName) -> bool {
    stated.record.name == *name
        && matches!(
            stated.record.r#type,
            RecordType::A | RecordType::Aaaa | RecordType::Cname
        )
}

/// Returns the refusal of `stated` at the name of `named`'s host.
fn claimed(stated: &Stated, named: &Named) -> String {
    format!(
        "name `{}` of host `{}`: {} requires `{} {}` at it",
        named.name, named.host, stated.source, stated.record.r#type, stated.record.name
    )
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use serde_json::{Value as Json, json};

    use provider::Requirements;

    use super::*;
    use crate::test_utils::{self, files, host, requirements, root, table};

    /// The machine of a host of `acme-infra` in `us-central1-a`.
    const MACHINE: &str = "project = \"acme-infra\"\nzone = \"us-central1-a\"\n\
                           machine-type = \"c4a-standard-1\"\ndisk = \"10GiB\"";

    /// What the locket `dev` requires: `own` beside its hosts, and of each host of `hosts`, named
    /// with whether its machine is of `acme-infra`, what it requires.
    fn dev(own: Json, hosts: &[(&str, bool, Json)]) -> Required {
        let root = root();
        let mut required = test_utils::required(&root, "dev");
        required.requirements = requirements(json!({ "records": own }));
        for (name, cloud, requires) in hosts {
            let machine = cloud.then(|| table(GOOGLE_CLOUD, MACHINE));
            let requires = requirements(requires.clone());
            host(
                &root,
                &mut required,
                name,
                "aarch64-linux",
                machine,
                requires,
            );
        }
        required
    }

    /// Returns the mapping of `required` onto the zone `012.dev` and the project `acme-infra`.
    fn mapped(required: &Required) -> Result<Locket, Error> {
        let files = files(&[
            ("cloudflare", "012.dev", ""),
            ("google-cloud", "acme-infra", "number = 1"),
        ]);
        Locket::new(required, &files, &root())
    }

    /// Returns why the mapping of `required` is refused.
    fn refused(required: &Required) -> String {
        match mapped(required) {
            Err(Error::Required(why)) => why,
            other => panic!("not refused as required: {other:?}"),
        }
    }

    // A record two sources require, a name two hosts require, a record at a host's name, and a
    // bucket Cloud Storage or IAM would refuse are refused, naming what conflicts.
    #[test]
    fn what_no_account_can_hold_is_refused_naming_it() {
        let txt = json!([{ "name": "012.dev", "type": "TXT", "value": "x" }]);
        let twice = dev(txt.clone(), &[("mail", false, json!({ "records": txt }))]);
        let named = json!({ "names": ["mail.012.dev"] });
        let both = dev(
            json!([]),
            &[("mail", true, named.clone()), ("web", true, named.clone())],
        );
        let a = json!([{ "name": "mail.012.dev", "type": "A", "value": "192.0.2.1" }]);
        let claimed = dev(a, &[("mail", true, named)]);
        let bucket = |host: &str, bucket: &str| {
            let requires = json!({ "buckets": { bucket: { "services": ["restic"] } } });
            dev(json!([]), &[(host, true, requires)])
        };
        let refusals = [
            refused(&twice),
            refused(&both),
            refused(&claimed),
            refused(&bucket("forge", &"b".repeat(45))),
            refused(&bucket("f", "b")),
        ];
        expect![[r#"
            duplicate record `012.dev TXT x`: the locket and host `mail` require it
            duplicate name `mail.012.dev`: hosts `mail` and `web` require it
            name `mail.012.dev` of host `mail`: the locket requires `A mail.012.dev` at it
            invalid bucket `bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb` of host `forge` in project `acme-infra`: its name `acme-infra-dev-forge-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb` is longer than 63 characters
            invalid bucket `b` of host `f` in project `acme-infra`: its provider `f-b` is not of 4 to 32 characters"#]]
        .assert_eq(&refusals.join("\n"));
    }

    // What no account holds is unmet, with why: a name or a record in no zone, a record of a type
    // no account holds, a name or the ports of a host whose machine no account holds, and a bucket
    // of a locket with no cloud host, whose project would hold it.
    #[test]
    fn what_no_account_holds_is_unmet_with_why() {
        let outside = json!([{ "name": "example.org", "type": "TXT", "value": "x" }]);
        let srv = json!([{ "name": "_sip._tcp.012.dev", "type": "SRV", "value": "0 5 5060 sip.012.dev" }]);
        let mut own = outside.as_array().cloned().unwrap_or_default();
        own.extend(srv.as_array().cloned().unwrap_or_default());
        let laptop = json!({
            "names": ["laptop.012.dev"],
            "ports": { "tcp": [{ "start": 22, "end": 22 }] },
            "buckets": { "backup": { "services": ["restic"] } },
        });
        let mapped = mapped(&dev(Json::Array(own), &[("laptop", false, laptop)])).expect("mapped");
        let unmet: BTreeMap<String, Unmet> = (mapped.unmet.into_iter())
            .map(|(requirement, unmet)| (requirement.to_string(), unmet))
            .collect();
        let laptop = test_utils::name("laptop");
        let expected = [
            ("record `example.org TXT x`", Unmet::Outside),
            (
                "record `_sip._tcp.012.dev SRV 0 5 5060 sip.012.dev`",
                Unmet::Type(RecordType::Srv),
            ),
            (
                "name `laptop.012.dev` of `laptop`",
                Unmet::NotCloud(laptop.clone()),
            ),
            ("ports of `laptop`", Unmet::NotCloud(laptop)),
            ("bucket `backup` of `laptop`", Unmet::NoCloud),
        ];
        let expected = expected.map(|(requirement, unmet)| (requirement.to_owned(), unmet));
        assert_eq!(unmet, BTreeMap::from(expected));
        assert!(mapped.satisfies.is_empty(), "{:?}", mapped.satisfies);
    }

    // A bucket of a host whose machine no account holds is in the one project the locket's cloud
    // hosts run in, in the region of the first, with the interval its requirement states.
    #[test]
    fn a_bucket_of_a_host_of_no_account_takes_the_lockets_project() {
        let laptop = json!({ "buckets": { "backup": { "services": ["restic"], "every": "1d" } } });
        let required = dev(
            json!([]),
            &[("laptop", false, laptop), ("mail", true, json!({}))],
        );
        let mapped = mapped(&required).expect("mapped");
        assert_eq!(mapped.unmet, BTreeMap::new());
        let written: Vec<_> = (mapped.buckets.iter())
            .map(|bucket| {
                let every = bucket.every.map(|every| every.as_secs());
                (
                    bucket.project.as_str(),
                    bucket.host.as_str(),
                    bucket.region.as_str(),
                    every,
                )
            })
            .collect();
        assert_eq!(
            written,
            [("acme-infra", "laptop", "us-central1", Some(86_400))]
        );
    }

    // A machine in a project `accounts/` does not declare, and a machine table that does not
    // read, are refused.
    #[test]
    fn a_machine_of_no_declared_project_is_refused() {
        let root = root();
        let mut required = test_utils::required(&root, "dev");
        let elsewhere = MACHINE.replace("acme-infra", "elsewhere");
        let none = Requirements::default();
        host(
            &root,
            &mut required,
            "web",
            "aarch64-linux",
            Some(table(GOOGLE_CLOUD, &elsewhere)),
            none.clone(),
        );
        assert!(matches!(mapped(&required), Err(Error::Project { .. })));
        let mut required = test_utils::required(&root, "dev");
        let unread = table(GOOGLE_CLOUD, "project = \"acme-infra\"");
        host(
            &root,
            &mut required,
            "web",
            "aarch64-linux",
            Some(unread),
            none,
        );
        assert!(matches!(mapped(&required), Err(Error::Table { .. })));
    }
}
