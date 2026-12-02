//! [`Declaration`]: the owner's accounts, read from `accounts/<provider>/<account>/`, and the
//! resources they declare.

use std::collections::BTreeMap;
use std::path::PathBuf;

use identity::Name;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use crate::error::{Error, Result};
use crate::plan::{Fields, Held, Plan, Unresolved};
use crate::requirements::Derived;
use crate::resource::{Kind, Provider, Resource};
use crate::{cloudflare, github, google_cloud, resend};

/// The directory of the owner's accounts, at the declaration's root.
pub const ACCOUNTS: &str = "accounts";

/// One account as the declaration holds it, `accounts/<provider>/<account>/`: its provider's
/// directory name, its own, and the text of its files.
#[derive(Debug, Clone)]
pub struct Source<'a> {
    /// The directory under `accounts/`: the provider's name.
    pub provider: &'a str,
    /// The directory under the provider's: the account's name.
    pub account: &'a str,
    /// `default.toml`: the account's own settings.
    pub default: &'a str,
    /// Each other `<name>.toml`, by name: one resource of the account, named by its file.
    pub files: BTreeMap<&'a str, &'a str>,
}

/// An account's files, parsed as its provider's grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum File {
    /// `accounts/cloudflare/<zone>/`: a zone and its groups of records; or
    /// `accounts/cloudflare/<account-id>/`: the Cloudflare account and its R2 buckets.
    Cloudflare(cloudflare::Directory),
    /// `accounts/github/<login>/`: an owner and its repositories.
    Github(github::Owner),
    /// A sending domain a host states, or stated in its previous system.
    Resend(resend::Domain),
    /// `accounts/google-cloud/<project>/`: a project, whose resources the locket's hosts
    /// declare.
    GoogleCloud(google_cloud::Project),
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

/// Declares `resource` with `fields` among `resources`.
///
/// # Errors
///
/// [`Error::Declared`] when another declared resource names the object it names.
pub(crate) fn insert(
    resources: &mut BTreeMap<Resource, Fields<Json>>,
    resource: Resource,
    fields: Fields<Json>,
) -> Result<()> {
    let named = resources.keys().find(|other| {
        other.account == resource.account
            && (other.kind.names(&resource.kind) || resource.kind.names(&other.kind))
    });
    if let Some(named) = named {
        return Err(Error::declared(format!(
            "duplicate object: `{resource}` and `{named}` name one object"
        )));
    }
    resources.insert(resource, fields);
    Ok(())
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
                "unsupported file `{dir}/{name}.toml`: a {provider} account takes `default.toml` \
                 only"
            ))),
            None => Ok(()),
        };
        Ok(match provider {
            Provider::Cloudflare if cloudflare::Account::names(source.account) => {
                let buckets = parse_each::<cloudflare::Bucket>(dir, &source.files)?;
                let account =
                    parse::<cloudflare::Account>(&default, source.default)?.with(dir, buckets)?;
                File::Cloudflare(cloudflare::Directory::Account(account))
            }
            Provider::Cloudflare => {
                let groups = parse_each::<cloudflare::Group>(dir, &source.files)?;
                let zone = parse::<cloudflare::Zone>(&default, source.default)?.with(groups);
                zone.validate(dir, source.account)?;
                File::Cloudflare(cloudflare::Directory::Zone(zone))
            }
            Provider::Github => File::Github(
                parse::<github::Owner>(&default, source.default)?.with(parse_each::<
                    github::RepositoryTable,
                >(
                    dir, &source.files
                )?),
            ),
            Provider::Resend => {
                return Err(Error::declared(format!(
                    "unsupported directory `{dir}/`: a host states each Resend domain it sends \
                     from as `locket.resend.<domain>`"
                )));
            }
            Provider::GoogleCloud => {
                alone()?;
                File::GoogleCloud(parse(&default, source.default)?)
            }
        })
    }

    /// Returns the resources the files declare, each with its declared fields.
    fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        match self {
            File::Cloudflare(file) => file.resources(),
            File::Github(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| (Kind::Github(kind), fields))
                .collect(),
            File::Resend(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| (Kind::Resend(kind), fields))
                .collect(),
            File::GoogleCloud(_) => Vec::new(),
        }
    }
}

/// The locket whose hosts' records a zone's client reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Owner {
    /// None: a zone's client reads no marked record.
    #[default]
    Absent,
    /// A locket whose hosts did not evaluate: no zone is read.
    Unevaluated,
    /// The locket of this id, whose marked records a zone's client reads.
    Locket(String),
}

/// The owner's accounts, and the resources they declare.
///
/// A `Declaration` exists only if every account's files parse as its provider's grammar, every
/// account's name is lower-case DNS labels joined by dots, and no two resources name one object.
/// A Google Cloud project is read only once [`Declaration::with_hosts`] gave the locket's hosts,
/// which declare its resources; [`Declaration::with_requirements`] adds what the hosts derive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declaration {
    pub(crate) accounts: BTreeMap<(Provider, String), File>,
    pub(crate) resources: BTreeMap<Resource, Fields<Json>>,
    pub(crate) derived: Vec<Derived>,
    pub(crate) owner: Owner,
}

impl Declaration {
    /// Returns the declaration of a locket whose hosts did not evaluate: no zone is read, as
    /// what its hosts derive of it is unknown.
    #[must_use]
    pub fn unevaluated(self) -> Declaration {
        Declaration {
            owner: Owner::Unevaluated,
            ..self
        }
    }

    /// Returns the plan of the declaration against `held`, as [`Plan::new`] plans, with each
    /// record the hosts derive from what another account holds resolved as `held` holds it: an
    /// address record from its cloud host's address, a Resend domain's records from the domain;
    /// pending while that is not held, failed while its account is unread, and failed where a
    /// record resolved is one another source declares.
    #[must_use]
    pub fn plan(&self, held: &Held) -> Plan {
        let mut declared = self.resources.clone();
        let mut unresolved = BTreeMap::new();
        for (resource, fields, why) in self
            .derived
            .iter()
            .flat_map(|derived| derived.resolve(held))
        {
            match why {
                Some(why) => {
                    unresolved.insert(resource, (fields, why));
                }
                None => {
                    if let Err(error) = insert(&mut declared, resource.clone(), fields.clone()) {
                        let failure = crate::Failure::Refused(error.to_string());
                        unresolved.insert(resource, (fields, Unresolved::Failed(failure)));
                    }
                }
            }
        }
        Plan::of(&declared, &unresolved, held)
    }

    /// Returns the declaration with `locket` and `hosts`, the locket's cloud hosts, given to
    /// each project, and their resources: in each project the locket's network, and each host's
    /// address, firewall rule and instance. Each project is read as the locket's alone.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when a host names a project `accounts/google-cloud/` does not declare,
    /// or a name of its objects is one Compute or Cloud Storage refuses
    /// ([`google_cloud::Locket::refused`]).
    pub fn with_hosts(
        mut self,
        locket: &google_cloud::Locket,
        hosts: impl IntoIterator<Item = google_cloud::Host>,
    ) -> Result<Declaration> {
        let mut projects: BTreeMap<String, Vec<google_cloud::Host>> = BTreeMap::new();
        for host in hosts {
            let (name, project) = (&host.name, &host.project);
            let account = (Provider::GoogleCloud, project.clone());
            if !self.accounts.contains_key(&account) {
                return Err(Error::declared(format!(
                    "unknown project `{project}` of host `{name}`: declare it as \
                     `{ACCOUNTS}/google-cloud/{project}/default.toml`"
                )));
            }
            projects.entry(project.clone()).or_default().push(host);
        }
        for ((_, project), file) in &mut self.accounts {
            if let File::GoogleCloud(declared) = file {
                let hosts = projects.remove(project).unwrap_or_default();
                for (kind, fields) in google_cloud::resources(locket, project, &hosts)? {
                    let resource = Resource {
                        account: project.clone(),
                        kind: Kind::GoogleCloud(kind),
                    };
                    insert(&mut self.resources, resource, fields)?;
                }
                declared.locket = Some((locket.clone(), hosts));
            }
        }
        Ok(self)
    }

    /// Returns the declaration of `accounts`.
    ///
    /// # Errors
    ///
    /// [`Error::Toml`] when an account's file breaks its provider's grammar, and
    /// [`Error::Declared`] when a provider is unknown, an account's name breaks the grammar of
    /// DNS labels joined by dots, an account holds a file its provider does not take, an
    /// account's file states what its provider forbids, or two resources name one object.
    pub fn new<'a>(accounts: impl IntoIterator<Item = Source<'a>>) -> Result<Declaration> {
        let mut declaration = Declaration::default();
        for source in accounts {
            let provider = source.provider.parse::<Provider>().map_err(|_| {
                Error::declared(format!(
                    "unknown provider `{}` under `{ACCOUNTS}/`: expected `cloudflare`, `github` or \
                     `google-cloud`",
                    source.provider
                ))
            })?;
            let dir = format!("{ACCOUNTS}/{provider}/{}", source.account);
            if !labels(source.account) {
                return Err(Error::declared(format!(
                    "invalid account `{}` of {provider}: must be lower-case DNS labels joined by \
                     dots",
                    source.account
                )));
            }
            let file = File::new(provider, &dir, &source)?;
            for (kind, fields) in file.resources() {
                let resource = Resource {
                    account: source.account.to_owned(),
                    kind,
                };
                insert(&mut declaration.resources, resource, fields)?;
            }
            declaration
                .accounts
                .insert((provider, source.account.to_owned()), file);
        }
        Ok(declaration)
    }

    /// Returns each declared resource with its declared fields.
    #[must_use]
    pub fn resources(&self) -> &BTreeMap<Resource, BTreeMap<String, Json>> {
        &self.resources
    }

    /// Returns the kinds `account` of `provider` declares: what its client reads beside the
    /// kinds its provider creates on request.
    pub(crate) fn scope(&self, provider: Provider, account: &str) -> Vec<&Kind> {
        self.resources
            .keys()
            .filter(|resource| resource.kind.provider() == provider && resource.account == account)
            .map(|resource| &resource.kind)
            .collect()
    }
}
