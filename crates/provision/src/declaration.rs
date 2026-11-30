//! [`Declaration`]: a cluster's provider accounts, read from `providers/<provider>/<account>/`,
//! and its hosts' [`Instance`] tables, held to each other, and the resources they declare and
//! derive.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use identity::{Cluster, Id, Name};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::error::{Error, Result};
use crate::plan::{Fields, Value};
use crate::record::{Kind, Provider, Resource};
use crate::{Mark, cloudflare, github, google, google_workspace, resend};

/// A host's `instance` table: the machine a provider runs for it.
///
/// ```toml
/// [hosts.cloud.instance.google]
/// machine-type   = "e2-micro"
/// zone           = "us-west1-b"
/// boot-disk-size = 30
/// hostname       = "cloud.012.dev"
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Instance {
    /// A Compute Engine instance.
    Google(google::Instance),
}

/// One account as the infra directory holds it, `providers/<provider>/<account>/`: its
/// provider's directory name, its own, and the text of its files.
#[derive(Debug, Clone)]
pub struct Source<'a> {
    /// The directory under `providers/`: the provider's name.
    pub provider: &'a str,
    /// The directory under the provider's: the account's name.
    pub account: &'a str,
    /// `default.toml`: the account's own settings.
    pub default: &'a str,
    /// Each other `<name>.toml`, by name: one thing of the account, named by its file.
    pub files: BTreeMap<&'a str, &'a str>,
}

/// An account's files, parsed as its provider's grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum File {
    /// `providers/google/<account>/`: a project.
    Google(google::Account),
    /// `providers/cloudflare/<zone>/`: a zone and its groups of records.
    Cloudflare(cloudflare::Zone),
    /// `providers/github/<login>/`: an owner and its repositories.
    Github(github::Owner),
    /// `providers/resend/<domain>/`: a sending domain.
    Resend(resend::Domain),
    /// `providers/google-workspace/<domain>/`: a Workspace domain, its users and its groups.
    GoogleWorkspace(google_workspace::Domain),
}

/// Returns `text`, the file `path`, parsed as `T`.
fn parse<T: DeserializeOwned>(path: &str, text: &str) -> Result<T> {
    toml::from_str(text).map_err(|source| Error::Toml {
        path: PathBuf::from(path),
        source,
    })
}

/// Returns each file of `files`, in the account directory `dir`, parsed as `T`, by name.
fn parse_each<T: DeserializeOwned>(
    dir: &str,
    files: &BTreeMap<&str, &str>,
) -> Result<Vec<(String, T)>> {
    files
        .iter()
        .map(|(name, text)| {
            Ok((
                (*name).to_owned(),
                parse(&format!("{dir}/{name}.toml"), text)?,
            ))
        })
        .collect()
}

/// Returns whether `name` is lower-case DNS labels joined by dots.
fn labels(name: &str) -> bool {
    name.split('.').all(|label| label.parse::<Name>().is_ok())
}

impl File {
    /// Returns the files of `source`, the account directory `dir` of `provider`, parsed.
    fn new(provider: Provider, dir: &str, source: &Source<'_>) -> Result<File> {
        let default = format!("{dir}/default.toml");
        let alone = || match source.files.keys().next() {
            Some(name) => Err(Error::declared(format!(
                "{dir}/: expected default.toml alone, as a {provider} account declares nothing \
                 else, found {name}.toml"
            ))),
            None => Ok(()),
        };
        Ok(match provider {
            Provider::Google => {
                alone()?;
                File::Google(parse(&default, source.default)?)
            }
            Provider::Cloudflare => {
                let groups = parse_each::<cloudflare::Group>(dir, &source.files)?;
                let zone = parse::<cloudflare::Zone>(&default, source.default)?
                    .with(groups.into_iter().map(|(_, group)| group));
                zone.validate(source.account)
                    .map_err(|message| Error::declared(format!("{dir}/: {message}")))?;
                File::Cloudflare(zone)
            }
            Provider::Github => File::Github(
                parse::<github::Owner>(&default, source.default)?.with(parse_each::<
                    github::RepositoryTable,
                >(
                    dir, &source.files
                )?),
            ),
            Provider::Resend => {
                alone()?;
                File::Resend(parse(&default, source.default)?)
            }
            Provider::GoogleWorkspace => File::GoogleWorkspace(
                parse::<google_workspace::Domain>(&default, source.default)?
                    .with(parse_each::<google_workspace::Thing>(dir, &source.files)?),
            ),
        })
    }

    /// Returns the resources the files declare, each with its declared fields.
    fn resources(&self) -> Vec<(Kind, Fields<Value>)> {
        let known = |(kind, fields): (Kind, Fields<serde_json::Value>)| {
            let fields = fields
                .into_iter()
                .map(|(field, value)| (field, Value::Known(value)))
                .collect();
            (kind, fields)
        };
        match self {
            File::Google(_) => Vec::new(),
            File::Cloudflare(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| known((Kind::Cloudflare(kind), fields)))
                .collect(),
            File::Github(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| known((Kind::Github(kind), fields)))
                .collect(),
            File::Resend(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| known((Kind::Resend(kind), fields)))
                .collect(),
            File::GoogleWorkspace(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| known((Kind::GoogleWorkspace(kind), fields)))
                .collect(),
        }
    }
}

/// A cluster's provider accounts and its hosts' instances.
///
/// A `Declaration` exists only if every account's files parse as its provider's grammar, every
/// account's name is lower-case DNS labels joined by dots, every instance names a provider with
/// exactly one account, every resource name fits its provider's limits, every `hostname` ends in
/// a zone one account declares, and no two resources name one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    cluster: Name,
    pub(crate) mark: Mark,
    pub(crate) accounts: BTreeMap<(Provider, String), File>,
    pub(crate) instances: BTreeMap<Name, Instance>,
}

/// A resource as the declaration states it: the host it derives from, the fields belmont holds
/// it to, and whether `--replace` names its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The host whose `instance` table derives it; `None` for a resource an account's file
    /// declares.
    pub(crate) host: Option<Name>,
    /// The declared fields, each known or assigned by another resource.
    pub(crate) fields: Fields<Value>,
    /// Whether the plan replaces it whatever its fields.
    pub(crate) replace: bool,
}

impl Declaration {
    /// Returns the declaration of the cluster `cluster`, whose id is `id`, with `accounts` and
    /// each host's instance.
    ///
    /// # Errors
    ///
    /// [`Error::Toml`] when an account's file breaks its provider's grammar, and
    /// [`Error::Declared`] when a provider is unknown, an account's name breaks the grammar of
    /// DNS labels joined by dots, an account holds a file its provider does not take, an
    /// account's file states what its provider forbids, an instance's provider has no account or
    /// several, a resource name is longer than its provider allows, a `hostname` ends in no
    /// declared zone, or two resources name one object.
    pub fn new<'a>(
        cluster: &Name,
        id: Id<Cluster>,
        accounts: impl IntoIterator<Item = Source<'a>>,
        instances: BTreeMap<Name, Instance>,
    ) -> Result<Declaration> {
        let provider = |name: &str| {
            name.parse::<Provider>().map_err(|_| {
                Error::declared(format!(
                    "expected a provider of `google`, `cloudflare`, `github`, `resend` or \
                     `google-workspace` under clusters/{cluster}/providers/, found `{name}`"
                ))
            })
        };
        let mut parsed = BTreeMap::new();
        for source in accounts {
            let provider = provider(source.provider)?;
            let dir = format!("clusters/{cluster}/providers/{provider}/{}", source.account);
            if !labels(source.account) {
                return Err(Error::declared(format!(
                    "{dir}/: expected an account's name as lower-case DNS labels joined by dots"
                )));
            }
            let file = File::new(provider, &dir, &source)?;
            parsed.insert((provider, source.account.to_owned()), file);
        }
        let declaration = Declaration {
            cluster: cluster.clone(),
            mark: Mark::new(id),
            accounts: parsed,
            instances,
        };
        declaration.validate()?;
        Ok(declaration)
    }

    /// Holds the relations between the hosts and the accounts.
    fn validate(&self) -> Result<()> {
        for (host, instance) in &self.instances {
            let Instance::Google(instance) = instance;
            self.account(Provider::Google, host)?;
            let name = google::name(&self.cluster, host);
            if name.len() > google::NAME_LENGTH {
                return Err(Error::declared(format!(
                    "host `{host}`: expected a Compute Engine name of at most {} characters, \
                     found `{name}`",
                    google::NAME_LENGTH
                )));
            }
            google::region(&instance.zone).ok_or_else(|| {
                Error::declared(format!(
                    "host `{host}`: expected a zone of a region, `<region>-<letter>`, found `{}`",
                    instance.zone
                ))
            })?;
            if let Some(hostname) = &instance.hostname {
                if !labels(hostname) {
                    return Err(Error::declared(format!(
                        "host `{host}`: expected `hostname` as lower-case DNS labels joined by \
                         dots, found `{hostname}`"
                    )));
                }
                self.zone(host, hostname)?;
            }
        }
        self.declared(&BTreeSet::new())?;
        Ok(())
    }

    /// Returns the one account of `provider`, which `host`'s instance needs.
    fn account(&self, provider: Provider, host: &Name) -> Result<&String> {
        let mut accounts = self
            .accounts
            .keys()
            .filter(|(of, _)| *of == provider)
            .map(|(_, name)| name);
        match (accounts.next(), accounts.next()) {
            (Some(account), None) => Ok(account),
            (None, _) => Err(Error::declared(format!(
                "host `{host}`: expected an account under providers/{provider}/, found none"
            ))),
            (Some(_), Some(_)) => Err(Error::declared(format!(
                "host `{host}`: expected one account under providers/{provider}/, found several"
            ))),
        }
    }

    /// Returns the Cloudflare zone `hostname`, the public name of `host`, ends in: the longest
    /// of the declared zones it ends in.
    fn zone(&self, host: &Name, hostname: &str) -> Result<&String> {
        self.accounts
            .iter()
            .filter(|(_, file)| matches!(file, File::Cloudflare(_)))
            .map(|((_, zone), _)| zone)
            .filter(|zone| *hostname == **zone || hostname.ends_with(&format!(".{zone}")))
            .max_by_key(|zone| zone.len())
            .ok_or_else(|| {
                Error::declared(format!(
                    "host `{host}`: expected `hostname` to end in a zone under \
                     providers/cloudflare/, found `{hostname}`"
                ))
            })
    }

    /// Returns the kinds each account declares or derives, by provider and account: what its
    /// client reads beside the kinds the cluster owns in it.
    pub(crate) fn scope(&self) -> BTreeMap<(Provider, String), Vec<Kind>> {
        let declared = self
            .declared(&BTreeSet::new())
            .expect("a validated declaration declares its resources");
        let mut scope: BTreeMap<(Provider, String), Vec<Kind>> = BTreeMap::new();
        for resource in declared.into_keys() {
            let key = (resource.kind.provider(), resource.account);
            scope.entry(key).or_default().push(resource.kind);
        }
        scope
    }

    /// Returns whether the declaration holds no account.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }

    /// Returns the resources the accounts' files declare and the hosts' instances derive, each with
    /// its declared fields, by resource. A field another resource assigns, the address of an `A`
    /// record and of an instance, is [`Value::Assigned`], which the plan resolves. Each host
    /// `replace` names has its instance replaced.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when `replace` names a host without an instance, or two resources
    /// name one object.
    pub fn declared(&self, replace: &BTreeSet<Name>) -> Result<BTreeMap<Resource, Declared>> {
        if let Some(host) = replace
            .iter()
            .find(|host| !self.instances.contains_key(*host))
        {
            return Err(Error::declared(format!(
                "--replace names `{host}`, which declares no instance"
            )));
        }
        let mut declared = BTreeMap::new();
        let mut insert = |resource: Resource, with: Declared| {
            let named = declared.keys().find(|other: &&Resource| {
                other.account == resource.account
                    && (other.kind.names(&resource.kind) || resource.kind.names(&other.kind))
            });
            if let Some(named) = named {
                return Err(Error::declared(format!(
                    "{resource} names the object {named} names"
                )));
            }
            declared.insert(resource, with);
            Ok(())
        };
        for ((_, account), file) in &self.accounts {
            for (kind, fields) in file.resources() {
                let resource = Resource {
                    account: account.clone(),
                    kind,
                };
                let with = Declared {
                    host: None,
                    fields,
                    replace: false,
                };
                insert(resource, with)?;
            }
        }
        for (host, instance) in &self.instances {
            let Instance::Google(instance) = instance;
            let account = self.account(Provider::Google, host)?.clone();
            let name = google::name(&self.cluster, host);
            let resource = |kind| Resource {
                account: account.clone(),
                kind: Kind::Google(kind),
            };
            let with = |fields, replace| Declared {
                host: Some(host.clone()),
                fields,
                replace,
            };
            let instance_resource = resource(google::Kind::Instance { name: name.clone() });
            let Some(hostname) = &instance.hostname else {
                insert(
                    instance_resource,
                    with(instance.fields(None), replace.contains(host)),
                )?;
                continue;
            };
            let address = resource(google::Kind::Address {
                region: google::region(&instance.zone)
                    .expect("a validated zone names its region")
                    .to_owned(),
                name: name.clone(),
            });
            let assigned = Value::Assigned(address.clone(), google::ADDRESS);
            insert(
                instance_resource,
                with(
                    instance.fields(Some(assigned.clone())),
                    replace.contains(host),
                ),
            )?;
            insert(address, with(Fields::new(), false))?;
            insert(
                resource(google::Kind::Firewall { name }),
                with(google::firewall_fields(), false),
            )?;
            let record = Resource {
                account: self.zone(host, hostname)?.clone(),
                kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
                    r#type: String::from("A"),
                    name: hostname.clone(),
                    content: None,
                }),
            };
            insert(
                record,
                with(
                    Fields::from([(String::from(cloudflare::CONTENT), assigned)]),
                    false,
                ),
            )?;
        }
        Ok(declared)
    }
}
