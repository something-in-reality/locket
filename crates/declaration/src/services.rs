//! [`services`]: the owner's accounts, read from `services/` at the declaration's
//! root, with each provider's token opened under the root seed. No cluster is read.

use std::collections::BTreeMap;
use std::path::Path;

use identity::{Root, Seed};
use nix::FileSystemObject;
use nix::Platform;
use provision::google_cloud::{self, Architecture, Port, Protocol};
use provision::{Provider, SERVICES};
use secrecy::SecretString;

use crate::declaration::Declaration;
use crate::error::{Error, Result};
use crate::host::{Host, Machine};
use crate::secret::{DEFAULT, Secret, TOKEN};
use crate::tree;

/// Reads the accounts `services/` declares in the declaration `infrastructure`, less
/// what its ignore files exclude, and opens each provider's client with its token,
/// `services/<provider>/ token.secret`, opened under `root`. Each provider's directory holds its
/// token and its accounts, each a directory of `default.toml` and one `<name>.toml` per resource. A
/// declaration without `services/` declares no account. A provider whose token is missing, fails to
/// open or fails to read as text is held with why.
///
/// The cloud hosts of `cluster` declare their Google Cloud projects' resources, and `images`,
/// when given, gives their boot disks; without a cluster, no project is read.
///
/// # Errors
///
/// [`Error::Io`] and [`Error::Ignore`] when the declaration fails to read, [`Error::Declared`]
/// when `services/` holds what its layout does not name, and [`Error::Provision`] when an
/// account's files break their provider's grammar or a cloud host names a project it does not
/// declare.
pub fn services<'a>(
    infrastructure: impl AsRef<Path>,
    root: &Seed<Root>,
    cluster: Option<&Declaration>,
    images: Option<&'a dyn provision::Images>,
) -> Result<provision::Accounts<'a>> {
    let directory = tree::directory(infrastructure)?;
    let dir = Path::new(SERVICES);
    let refused = |path: &Path| {
        Error::declared(format!(
            "unexpected `{}`: expected `{SERVICES}/<provider>/{TOKEN}` and \
             `{SERVICES}/<provider>/<account>/{DEFAULT}.toml` with `<name>.toml` beside it",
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
                    "unknown provider `{provider}` in `{SERVICES}/`"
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
    if let Some(cluster) = cluster {
        declaration = declaration.with_hosts(cluster.hosts().filter_map(cloud))?;
    }
    Ok(declaration.open(|provider| token(&directory, root, provider), images))
}

/// Returns `host` as its Google Cloud project's resources derive from it, when it is a cloud
/// host: its firewall admits its ports and the daemon's.
fn cloud(host: &Host) -> Option<google_cloud::Host> {
    let Machine::Cloud(cloud) = host.machine() else {
        return None;
    };
    let architecture = match host.platform() {
        Platform::Aarch64Linux | Platform::Aarch64Darwin => Architecture::Arm64,
        Platform::X86_64Linux | Platform::X86_64Darwin => Architecture::X86_64,
    };
    let daemon = Port::new(Protocol::Udp, protocol::Relay::PORT);
    Some(google_cloud::Host {
        name: host.name().to_string(),
        project: cloud.project().to_owned(),
        zone: cloud.zone().clone(),
        machine_type: cloud.machine_type().to_owned(),
        disk: cloud.disk(),
        architecture,
        ports: host.ports().iter().copied().chain([daemon]).collect(),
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
