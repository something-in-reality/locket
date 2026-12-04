//! [`Locket`]: what the locket requires, mapped onto the objects of its accounts. Each kind's
//! `desired` reads it, and the plan's `satisfies` is its own.
//!
//! The mapping is the crate's table "From requirements to objects": a name becomes an address
//! record of its host's Compute Engine address in the zone that holds it, a record a record
//! there, a host's ports its instance's firewall rule, a host's bucket a Cloud Storage bucket with
//! its provider in the locket's workload identity pool, and the locket's bucket the store's
//! bucket and service account. A requirement no account holds is unmet, with a note of why; one
//! no account can hold as stated is refused.

use std::collections::BTreeSet;

use identity::{Name, Root, Seed};
use p256::ecdsa::VerifyingKey;
use provider::{DomainName, Record, RecordType, Required, Requirement};

use crate::cloudflare::{self, COMMENT_LENGTH};
use crate::engine::Provider as _;
use crate::error::Error;
use crate::files::Files;
use crate::google_cloud::{self, Machine, Store as StoreTable, federation};
use crate::{dns, mark};

/// The kind of the tables this crate reads: a host's `machine`, the locket's `bucket`.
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
    /// Writes `the locket` or `host `<name>``.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Locket => f.write_str("the locket"),
            Source::Host(host) => write!(f, "host `{host}`"),
        }
    }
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
}

impl Written {
    /// Returns its subject, the id of its provider in the pool: `<host>-<name>`.
    pub(crate) fn subject(&self) -> String {
        federation::subject(self.host.as_str(), self.name.as_str())
    }
}

/// The locket's bucket, `<project>-<locket>`, and the store hosts that write it.
#[derive(Debug, Clone)]
pub(crate) struct Store {
    /// The project that holds it.
    pub(crate) project: String,
    /// The region of its first store host in the project, which it is created in.
    pub(crate) region: String,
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
    /// The bucket behind its blob store, where it is of kind `google-cloud`.
    pub(crate) store: Option<Store>,
    /// The requirements the accounts hold.
    pub(crate) satisfies: BTreeSet<Requirement>,
    /// Why each requirement the accounts do not hold is unmet.
    pub(crate) unmet: Vec<String>,
}

impl Locket {
    /// Maps `required` onto the accounts of `files`, each host's bucket keyed by the key `root`
    /// derives for it.
    ///
    /// # Errors
    ///
    /// [`Error::Table`] and [`Error::Project`] for a `google-cloud` table that does not read or
    /// names an undeclared project; [`Error::Required`] for what no account can hold as stated:
    /// two hosts requiring one name, a record at another host's name, a record twice, a mark
    /// longer than Cloudflare holds, or a name Compute Engine, Cloud Storage or IAM refuses.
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
            store: None,
            satisfies: BTreeSet::new(),
            unmet: Vec::new(),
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
        locket.store(required, &projects)?;
        let store = locket.store.as_ref().map(|store| store.project.clone());
        for host in &mut locket.cloud {
            host.store &= store.as_ref() == Some(&host.project);
        }
        for requirement in required.iter() {
            let met = match &requirement {
                Requirement::Store => continue,
                Requirement::Record { host, record } => {
                    locket.record(&zones, Source::of(host.as_ref()), record)?
                }
                Requirement::Name { host, name } => locket.name(&zones, host.as_ref(), name)?,
                Requirement::Ports { host } => locket.ports(host),
                Requirement::Bucket { host, name } => {
                    locket.bucket(root, required, &projects, host.as_ref(), name)?
                }
            };
            match met {
                Ok(()) => {
                    locket.satisfies.insert(requirement);
                }
                Err(why) => locket.unmet.push(format!("{requirement}: {why}")),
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
            store: None,
            satisfies: BTreeSet::new(),
            unmet: Vec::new(),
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

    /// Returns the store's bucket, where it is in `project`.
    pub(crate) fn stored(&self, project: &str) -> Option<&Store> {
        self.store.as_ref().filter(|store| store.project == project)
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
            let store = required.locket.store.contains(name);
            if let Some(refused) = self
                .owner
                .refused(&machine.project, name.as_str())
                .or_else(|| store.then(|| self.owner.refused_account()).flatten())
            {
                return Err(Error::Required(refused));
            }
            self.cloud
                .push(google_cloud::Host::new(host, machine, store));
        }
        Ok(())
    }

    /// Reads the locket's bucket, where it is of kind `google-cloud`: in the region of its
    /// first store host in its project, and unmet where none runs there.
    fn store(&mut self, required: &Required, projects: &[&str]) -> Result<(), Error> {
        let Some(table) =
            (required.locket.bucket.as_ref()).filter(|table| table.kind == GOOGLE_CLOUD)
        else {
            return Ok(());
        };
        let owner = || String::from("[locket] bucket");
        let store: StoreTable = table
            .value
            .clone()
            .try_into()
            .map_err(|source| Error::Table {
                owner: owner(),
                source,
            })?;
        if !projects.contains(&store.project.as_str()) {
            return Err(Error::Project {
                owner: owner(),
                project: store.project,
            });
        }
        if let Some(refused) = self.owner.refused_account() {
            return Err(Error::Required(refused));
        }
        let first = (required.locket.store.iter()).find_map(|name| {
            self.hosts(&store.project)
                .find(|host| host.name == name.as_str())
        });
        match first {
            Some(host) => {
                self.store = Some(Store {
                    region: host.zone.region().to_owned(),
                    project: store.project,
                });
                self.satisfies.insert(Requirement::Store);
            }
            None => self.unmet.push(format!(
                "{}: no store host runs in project `{}`",
                Requirement::Store,
                store.project
            )),
        }
        Ok(())
    }

    /// Maps `record`, which `source` requires, onto the zone that holds it.
    fn record(
        &mut self,
        zones: &[&str],
        source: Source,
        record: &Record,
    ) -> Result<Result<(), String>, Error> {
        let Some(zone) = dns::zone(zones.iter().copied(), &record.name) else {
            return Ok(Err(outside()));
        };
        let record = match cloudflare::Record::try_from(record) {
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
    ) -> Result<Result<(), String>, Error> {
        let Some(host) = host else {
            return Ok(Err(String::from("a name resolves to a host's address")));
        };
        let Some(zone) = dns::zone(zones.iter().copied(), name) else {
            return Ok(Err(outside()));
        };
        let Some(cloud) = self.cloud.iter().find(|cloud| cloud.name == host.as_str()) else {
            return Ok(Err(String::from(
                "only a host whose machine is of kind `google-cloud` has an address its account holds",
            )));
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
    fn ports(&self, host: &Name) -> Result<(), String> {
        match self.cloud.iter().any(|cloud| cloud.name == host.as_str()) {
            true => Ok(()),
            false => Err(String::from(
                "only a host whose machine is of kind `google-cloud` has a firewall its account \
                 holds",
            )),
        }
    }

    /// Maps the bucket `name`, which `host` requires, onto a bucket of the locket's project: the
    /// store's, else the one `accounts/` declares; in the host's region where it is a cloud host
    /// of the project, else the project's first cloud host's.
    fn bucket(
        &mut self,
        root: &Seed<Root>,
        required: &Required,
        projects: &[&str],
        host: Option<&Name>,
        name: &Name,
    ) -> Result<Result<(), String>, Error> {
        let Some(host) = host else {
            return Ok(Err(String::from("a bucket is written by a host's service")));
        };
        let project = match (&self.store, projects) {
            (Some(store), _) => store.project.clone(),
            (None, [project]) => (*project).to_owned(),
            (None, _) => {
                return Ok(Err(String::from(
                    "no project holds it: name one as `[locket] bucket = { google-cloud = { \
                     project } }`, or declare one project in `accounts/google-cloud/`",
                )));
            }
        };
        let region = match (self
            .hosts(&project)
            .find(|cloud| cloud.name == host.as_str()))
        .or_else(|| self.hosts(&project).next())
        {
            Some(cloud) => cloud.zone.region().to_owned(),
            None => {
                return Ok(Err(format!(
                    "no host whose machine is of kind `google-cloud` runs in project \
                     `{project}`, whose region it takes"
                )));
            }
        };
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
        let seed = root.child(&required.locket.name).child(host);
        let key = *seed.p256_key(name.as_str()).verifying_key();
        self.buckets.push(Written {
            project,
            host: host.clone(),
            name: name.clone(),
            key,
            region,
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

/// Why a name or a record is unmet that no zone holds.
fn outside() -> String {
    String::from("no zone holds it: declare the zone as `accounts/cloudflare/<zone>.toml`")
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
        let mut required = test_utils::required(&root, "dev", None, &[]);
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
            let requires = json!({ "buckets": { bucket: { "service": "restic" } } });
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
    // in a project no cloud host runs in.
    #[test]
    fn what_no_account_holds_is_unmet_with_why() {
        let outside = json!([{ "name": "example.org", "type": "TXT", "value": "x" }]);
        let srv = json!([{ "name": "_sip._tcp.012.dev", "type": "SRV", "value": "0 5 5060 sip.012.dev" }]);
        let mut own = outside.as_array().cloned().unwrap_or_default();
        own.extend(srv.as_array().cloned().unwrap_or_default());
        let laptop = json!({
            "names": ["laptop.012.dev"],
            "ports": { "tcp": [{ "start": 22, "end": 22 }] },
            "buckets": { "backup": { "service": "restic" } },
        });
        let mapped = mapped(&dev(Json::Array(own), &[("laptop", false, laptop)])).expect("mapped");
        expect![[r#"
            record `example.org TXT x`: no zone holds it: declare the zone as `accounts/cloudflare/<zone>.toml`
            record `_sip._tcp.012.dev SRV 0 5 5060 sip.012.dev`: no account holds a record of type SRV
            name `laptop.012.dev` of `laptop`: only a host whose machine is of kind `google-cloud` has an address its account holds
            ports of `laptop`: only a host whose machine is of kind `google-cloud` has a firewall its account holds
            bucket `backup` of `laptop`: no host whose machine is of kind `google-cloud` runs in project `acme-infra`, whose region it takes"#]].assert_eq(&mapped.unmet.join("\n"));
        assert!(mapped.satisfies.is_empty(), "{:?}", mapped.satisfies);
    }

    // A machine in a project `accounts/` does not declare, and a machine table that does not
    // read, are refused.
    #[test]
    fn a_machine_of_no_declared_project_is_refused() {
        let root = root();
        let mut required = test_utils::required(&root, "dev", None, &[]);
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
        let mut required = test_utils::required(&root, "dev", None, &[]);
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
