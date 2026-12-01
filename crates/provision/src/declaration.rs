//! [`Declaration`]: the owner's accounts, read from `services/<provider>/<account>/`, and the
//! resources they declare.

use std::collections::BTreeMap;
use std::path::PathBuf;

use identity::Name;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use crate::error::{Error, Result};
use crate::plan::Fields;
use crate::resource::{Kind, Provider, Resource};
use crate::{cloudflare, github, google_cloud, google_workspace, resend};

/// The directory of the owner's accounts, at the declaration's root.
pub const SERVICES: &str = "services";

/// One account as the declaration holds it, `services/<provider>/<account>/`: its provider's
/// directory name, its own, and the text of its files.
#[derive(Debug, Clone)]
pub struct Source<'a> {
    /// The directory under `services/`: the provider's name.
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
    /// `services/cloudflare/<zone>/`: a zone and its groups of records; or
    /// `services/cloudflare/<account-id>/`: the Cloudflare account and its R2 buckets.
    Cloudflare(cloudflare::Directory),
    /// `services/github/<login>/`: an owner and its repositories.
    Github(github::Owner),
    /// `services/resend/<domain>/`: a sending domain.
    Resend(resend::Domain),
    /// `services/google-workspace/<domain>/`: a Workspace domain, its users and its groups.
    GoogleWorkspace(google_workspace::Domain),
    /// `services/google-cloud/<project>/`: a project, whose resources the cluster's hosts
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
                let zone = parse::<cloudflare::Zone>(&default, source.default)?
                    .with(groups.into_iter().map(|(_, group)| group));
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
                alone()?;
                File::Resend(parse(&default, source.default)?)
            }
            Provider::GoogleWorkspace => {
                File::GoogleWorkspace(
                    parse::<google_workspace::Domain>(&default, source.default)?.with(
                        parse_each::<google_workspace::Resource>(dir, &source.files)?,
                    ),
                )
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
            File::Cloudflare(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| (Kind::Cloudflare(kind), fields))
                .collect(),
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
            File::GoogleWorkspace(file) => file
                .resources()
                .into_iter()
                .map(|(kind, fields)| (Kind::GoogleWorkspace(kind), fields))
                .collect(),
            File::GoogleCloud(_) => Vec::new(),
        }
    }
}

/// The owner's accounts, and the resources they declare.
///
/// A `Declaration` exists only if every account's files parse as its provider's grammar, every
/// account's name is lower-case DNS labels joined by dots, and no two resources name one object.
/// A Google Cloud project is read only once [`Declaration::with_hosts`] gave the cluster's hosts,
/// which declare its resources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declaration {
    pub(crate) accounts: BTreeMap<(Provider, String), File>,
    pub(crate) resources: BTreeMap<Resource, Fields<Json>>,
    pub(crate) hosts: bool,
}

impl Declaration {
    /// Returns the declaration with the resources of `hosts`, the cluster's cloud hosts, in
    /// their projects: each project's network, and each host's address, firewall rule and
    /// instance.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when a host names a project `services/google-cloud/` does not declare,
    /// or a host's staging bucket, `<project>-belmont-<host>`, is longer than the 63 characters
    /// Cloud Storage takes.
    pub fn with_hosts(
        mut self,
        hosts: impl IntoIterator<Item = google_cloud::Host>,
    ) -> Result<Declaration> {
        let mut projects: BTreeMap<String, Vec<google_cloud::Host>> = BTreeMap::new();
        for host in hosts {
            let (name, project) = (&host.name, &host.project);
            let account = (Provider::GoogleCloud, project.clone());
            if !self.accounts.contains_key(&account) {
                return Err(Error::declared(format!(
                    "unknown project `{project}` of host `{name}`: declare it as \
                     `{SERVICES}/google-cloud/{project}/default.toml`"
                )));
            }
            let bucket = format!("{project}-belmont-{name}");
            if bucket.len() > 63 {
                return Err(Error::declared(format!(
                    "invalid host `{name}` of project `{project}`: its staging bucket \
                     `{bucket}` is longer than 63 characters"
                )));
            }
            projects.entry(project.clone()).or_default().push(host);
        }
        for (project, hosts) in projects {
            for (kind, fields) in google_cloud::resources(&hosts) {
                let resource = Resource {
                    account: project.clone(),
                    kind: Kind::GoogleCloud(kind),
                };
                self.insert(resource, fields)?;
            }
        }
        self.hosts = true;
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
                    "unknown provider `{}` under `{SERVICES}/`: expected `cloudflare`, `github`, \
                     `resend`, `google-workspace` or `google-cloud`",
                    source.provider
                ))
            })?;
            let dir = format!("{SERVICES}/{provider}/{}", source.account);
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
                declaration.insert(resource, fields)?;
            }
            declaration
                .accounts
                .insert((provider, source.account.to_owned()), file);
        }
        Ok(declaration)
    }

    /// Declares `resource` with `fields`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when another declared resource names the object it names.
    fn insert(&mut self, resource: Resource, fields: Fields<Json>) -> Result<()> {
        let named = self.resources.keys().find(|other| {
            other.account == resource.account
                && (other.kind.names(&resource.kind) || resource.kind.names(&other.kind))
        });
        if let Some(named) = named {
            return Err(Error::declared(format!(
                "duplicate object: `{resource}` and `{named}` name one object"
            )));
        }
        self.resources.insert(resource, fields);
        Ok(())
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
