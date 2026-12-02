//! [`accounts`], the owner's accounts in `accounts/`.

use std::collections::BTreeMap;
use std::path::Path;

use identity::{Name, Root, Seed};
use nix::FileSystemObject;
use nix::Platform;
use provision::google_cloud::{self, Architecture};
use provision::{ACCOUNTS, Provider, Requirements};
use secrecy::SecretString;

use crate::declaration::Declaration;
use crate::error::{Error, Result};
use crate::host::{Host, Machine};
use crate::secret::{DEFAULT, Secret, TOKEN};
use crate::tree;

/// The locket whose hosts declare resources of the accounts, as [`accounts`] reads them beside
/// `accounts/`.
#[derive(Debug, Clone, Copy)]
pub enum Locket<'a> {
    /// No locket: `accounts/` alone.
    Absent,
    /// A locket whose hosts did not evaluate: no project or zone, whose resources its hosts
    /// declare, is read.
    Unevaluated,
    /// A locket, with what each of its hosts requires of the accounts, by name.
    Evaluated(&'a Declaration, &'a BTreeMap<Name, Requirements>),
}

/// Reads the accounts `accounts/` declares in the declaration `infrastructure`, less what its
/// ignore files exclude, and opens each provider's client.
///
/// Each provider's directory holds its token, `token.secret`, opened under `root`, and its
/// accounts, each a directory of `default.toml` and one `<name>.toml` per resource. A declaration
/// without `accounts/` declares no account. A provider whose token cannot be opened as text is
/// held with why.
///
/// The cloud hosts of `locket`, once evaluated, declare their Google Cloud projects' resources,
/// each project read as the locket's alone, with `images`, if given, as their disks, and each
/// host's firewall rule admitting the ports its requirements name; otherwise no project is
/// read. Its hosts' requirements derive records of the zones, each zone's client reading the
/// records the locket marks ([`provision::Declaration::with_requirements`]); a locket that did
/// not evaluate reads no zone.
///
/// # Errors
///
/// - [`Error::Io`] or [`Error::Ignore`] if the declaration cannot be read.
/// - [`Error::Declared`] if `accounts/` holds what its layout does not name.
/// - [`Error::Provision`] if an account breaks its provider's grammar, a cloud host names an
///   undeclared project, or a host's requirements conflict with a zone or another host's.
pub fn accounts<'a>(
    infrastructure: impl AsRef<Path>,
    root: &Seed<Root>,
    locket: Locket<'_>,
    images: Option<&'a dyn provision::Images>,
) -> Result<provision::Accounts<'a>> {
    let directory = tree::directory(infrastructure)?;
    let dir = Path::new(ACCOUNTS);
    let refused = |path: &Path| {
        Error::declared(format!(
            "unexpected `{}`: expected `{ACCOUNTS}/<provider>/{TOKEN}` and \
             `{ACCOUNTS}/<provider>/<account>/{DEFAULT}.toml` with `<name>.toml` beside it",
            path.display()
        ))
    };
    let mut accounts = Vec::new();
    if let Some(object) = tree::within(&directory, dir) {
        let FileSystemObject::Directory(providers) = object else {
            return Err(refused(dir));
        };
        for (provider, object) in providers {
            let path = dir.join(provider);
            let (Some(provider), FileSystemObject::Directory(entries)) =
                (provider.to_str(), object)
            else {
                return Err(refused(&path));
            };
            if provider.parse::<Provider>().is_err() {
                return Err(Error::declared(format!(
                    "unknown provider `{provider}` in `{ACCOUNTS}/`"
                )));
            }
            for (name, object) in entries {
                let path = path.join(name);
                let name = name.to_str().ok_or_else(|| refused(&path))?;
                match object {
                    FileSystemObject::Regular { .. } if name == TOKEN => {}
                    FileSystemObject::Directory(files) => {
                        let mut default = None;
                        let mut resources = BTreeMap::new();
                        for (file, object) in files {
                            let path = path.join(file);
                            let (Some(stem), FileSystemObject::Regular { contents, .. }) = (
                                file.to_str()
                                    .and_then(|file| file.strip_suffix(".toml"))
                                    .filter(|stem| !stem.is_empty()),
                                object,
                            ) else {
                                return Err(refused(&path));
                            };
                            let text = std::str::from_utf8(contents).map_err(|_| refused(&path))?;
                            if stem == DEFAULT {
                                default = Some(text);
                            } else {
                                resources.insert(stem, text);
                            }
                        }
                        let default = default
                            .ok_or_else(|| refused(&path.join(format!("{DEFAULT}.toml"))))?;
                        accounts.push(provision::Source {
                            provider,
                            account: name,
                            default,
                            files: resources,
                        });
                    }
                    _ => return Err(refused(&path)),
                }
            }
        }
    }
    let mut declaration = provision::Declaration::new(accounts)?;
    match locket {
        Locket::Evaluated(cluster, requirements) => {
            let owner = google_cloud::Locket {
                name: cluster.name().to_string(),
                id: cluster.id().to_z32(),
            };
            let hosts = cluster.hosts().filter_map(|host| {
                let ports = requirements
                    .get(host.name())
                    .map(|required| &required.ports);
                cloud(host, ports.into_iter().flatten().copied())
            });
            declaration = declaration
                .with_hosts(&owner, hosts)?
                .with_requirements(&owner, requirements)?;
        }
        Locket::Unevaluated => declaration = declaration.unevaluated(),
        Locket::Absent => {}
    }
    Ok(declaration.open(|provider| token(&directory, root, provider), images))
}

/// Returns `host` as its Google Cloud project's resources derive it, if it is a cloud host; its
/// firewall admits `ports`, those its system's firewall admits.
fn cloud(
    host: &Host,
    ports: impl IntoIterator<Item = google_cloud::Port>,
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
    })
}

/// Opens `provider`'s token within `directory` under `root`.
fn token(
    directory: &FileSystemObject,
    root: &Seed<Root>,
    provider: Provider,
) -> Result<SecretString> {
    let secret = Secret::token(provider);
    let opened = secret.open(root, directory)?;
    let text = std::str::from_utf8(&opened)
        .map_err(|_| Error::declared(format!("invalid token `{secret}`: not UTF-8 text")))?;
    Ok(SecretString::from(text.to_owned()))
}
