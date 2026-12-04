//! [`Compute`]: the driver of the machines of kind `google-cloud`, each a Compute Engine instance.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Seek as _, SeekFrom};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::future::join_all;
use identity::{Credential, Name};
use provider::{
    Action, Boot, Change, Driver, Host, Image, Machines, Outcome, Reach, Required, Stage,
};
use secrecy::SecretString;

use super::instance::{Boot as Disk, CREATION, Spec};
use super::kinds::{Instance, InstanceState, Key};
use super::table::Machine as Table;
use super::{Client, Endpoints, Locket, Project};
use crate::engine::{Held, Kind as _, bounded, differences};
use crate::http::{Call, Failure};
use crate::locket::GOOGLE_CLOUD;

/// The machines of kind `google-cloud`: each host's Compute Engine instance, `<locket>-<host>`, in
/// the project, zone and machine type its [`Machine`](super::Machine) table states.
///
/// [`Driver::plan`] reads the instances the locket's mark carries in every project of
/// `accounts/google-cloud/` (the instance kind's list): a host's absent instance is created, one that
/// differs from its table is set in place or, where Compute cannot set the difference, replaced,
/// as is an unlabelled one whose host has not reported ([`provider::Host::reported`]); the
/// instance of a host that has reported is labelled `locket-reported` in place, and the instance of a
/// host the locket no longer has is deleted, its disks with it.
/// [`Driver::apply`] makes the instance from the host's image, kept in the project as
/// `<locket>-<digest>` once imported, by one of the instances made at once, or from the snapshot its table's `restore` names, with the
/// host's credential on a volume its first boot takes it from; the network, address, firewall
/// rule and snapshot schedule it is made with are the provider's, applied before
/// ([`Accounts`](crate::Accounts)). An instance is reached on the locket's network
/// alone ([`Driver::reach`]), and [`Driver::console`] reads its serial port's output.
///
/// It is opened by [`Accounts::compute`](crate::Accounts::compute) for one locket.
#[derive(Debug)]
pub struct Compute {
    locket: Locket,
    projects: BTreeMap<String, Project>,
    key: Result<SecretString, Failure>,
    endpoints: Endpoints,
    importing: tokio::sync::Mutex<()>,
}

/// The instances the locket's mark carries, by host, each with its project.
type Instances = BTreeMap<String, (String, Held<Instance>)>;

impl Compute {
    /// Returns the driver of `locket`'s machines in `projects`, reached with the token `key`
    /// against `endpoints`.
    pub(crate) fn new(
        locket: &provider::Locket,
        projects: BTreeMap<String, Project>,
        key: Result<SecretString, Failure>,
        endpoints: Endpoints,
    ) -> Compute {
        Compute {
            locket: Locket {
                name: locket.name.to_string(),
                id: locket.id.to_z32(),
            },
            projects,
            key,
            endpoints,
            importing: tokio::sync::Mutex::new(()),
        }
    }

    /// Returns the client of `project`, which `owner` names.
    fn client(&self, project: &str, owner: &str) -> provider::Result<Client> {
        let held = self
            .projects
            .get(project)
            .ok_or_else(|| provider::Error::Refused {
                what: owner.to_owned(),
                source: Box::new(crate::Error::Project {
                    owner: owner.to_owned(),
                    project: project.to_owned(),
                }),
            })?;
        Client::new(
            project,
            self.locket.clone(),
            held.number,
            self.key.as_ref(),
            &self.endpoints,
        )
        .map_err(|failure| failure.into_error(format!("project `{project}`")))
    }

    /// Returns `host`'s machine table, the project's client, and the instance's name.
    fn open(&self, host: &Host) -> provider::Result<(super::Host, Client, String)> {
        let refused = |source: Box<dyn std::error::Error + Send + Sync>| provider::Error::Refused {
            what: format!("host `{}`", host.name),
            source,
        };
        let table = (host.machine.as_ref())
            .filter(|table| table.kind == GOOGLE_CLOUD)
            .ok_or_else(|| refused(format!("no machine of kind `{GOOGLE_CLOUD}`").into()))?;
        let machine: Table = table
            .value
            .clone()
            .try_into()
            .map_err(|error: toml::de::Error| refused(Box::new(error)))?;
        let declared = super::Host::new(host, machine);
        let client = self.client(&declared.project, &format!("host `{}`", host.name))?;
        let name = self.locket.named(host.name.as_str());
        Ok((declared, client, name))
    }

    /// Reads the instances of every project, the projects at once: those the locket's mark
    /// carries, by host, and what the projects say of the rest.
    ///
    /// # Errors
    ///
    /// The first project in order failing to read, and an instance of a host of `hosts` another
    /// locket marks.
    async fn instances(
        &self,
        hosts: &BTreeMap<Name, Host>,
    ) -> provider::Result<(Instances, Vec<String>)> {
        let mut instances = Instances::new();
        let mut notes = Vec::new();
        let listings = self.projects.keys().map(|project| async move {
            let client = self.client(project, &format!("project `{project}`"))?;
            let listed = Instance::list(&client, &[]).await;
            let listing =
                listed.map_err(|failure| failure.into_error(format!("project `{project}`")))?;
            Ok::<_, provider::Error>((project, listing))
        });
        for listing in join_all(listings).await {
            let (project, listing) = listing?;
            if let Some((key, failure)) = listing.failed.into_iter().next() {
                return Err(failure.into_error(format!("instance `{key}` of project `{project}`")));
            }
            for (key, locket) in listing.foreign {
                let Key::Marked(host) = &key else { continue };
                if hosts.keys().any(|name| name.as_str() == host) {
                    return Err(provider::Error::Refused {
                        what: format!("host `{host}`"),
                        source: format!("its instance in `{project}` is locket `{locket}`'s")
                            .into(),
                    });
                }
            }
            notes.extend(listing.notes);
            for held in listing.held {
                if let Key::Marked(host) = &held.key {
                    instances.insert(host.clone(), (project.clone(), held));
                }
            }
        }
        Ok((instances, notes))
    }

    /// Returns the change `host`'s instance needs, `held` where a project holds it: created where
    /// absent; replaced where it is in another project, it lacks the label `locket-reported` and its
    /// host has not reported, or it differs as Compute cannot set; and set in place where it
    /// differs otherwise, labelled once its host has reported.
    fn change(
        &self,
        host: &Host,
        held: Option<&(String, Held<Instance>)>,
    ) -> provider::Result<Option<Change>> {
        let (declared, _, _) = self.open(host)?;
        let object = |project: &str| format!("{GOOGLE_CLOUD}/{project}/instance/{}", host.name);
        let Some((project, held)) = held else {
            return Ok(Some(Change {
                action: Action::Create,
                object: object(&declared.project),
                differences: Vec::new(),
            }));
        };
        if *project != declared.project {
            return Ok(Some(Change {
                action: Action::Replace,
                object: object(&declared.project),
                differences: vec![
                    format!("project: {project} -> {}", declared.project),
                    String::from("deletes its disks; the driver makes it again"),
                ],
            }));
        }
        if !held.state.reported && host.reported == Some(false) {
            return Ok(Some(Change {
                action: Action::Replace,
                object: object(project),
                differences: vec![
                    String::from("its host has never reported on the log"),
                    String::from("deletes its disks; the driver makes it again"),
                ],
            }));
        }
        let wanted = wanted(&self.locket, &declared, host, &held.state);
        let differences = differences(&held.state, &wanted);
        if differences.is_empty() {
            return Ok(None);
        }
        let action = match Instance::replaces(&held.state, &wanted) {
            true => Action::Replace,
            false => Action::Update,
        };
        let effect = Instance::effect(&held.key, &held.state, Some(&wanted));
        let differences = (differences.iter().map(ToString::to_string))
            .chain(effect.map(str::to_owned))
            .collect();
        Ok(Some(Change {
            action,
            object: object(project),
            differences,
        }))
    }

    /// Makes the instance of `host` as `boot` boots it, from its image or the snapshot its table
    /// restores, with its credential on its volume: stages what the project does not keep,
    /// creates the instance on the locket's network at the host's address, and deletes what it
    /// staged, reporting each stage. Returns the instance's id, `<zone>/<name>`.
    async fn create(
        &self,
        host: &Host,
        boot: Boot<'_>,
        report: &mut (dyn FnMut(Stage) + Send),
    ) -> provider::Result<String> {
        let (declared, client, name) = self.open(host)?;
        let failed = |failure: Failure| failure.into_error(format!("instance `{name}`"));
        let volume = volume(boot.credential).map_err(|error| failed(unknown(&error)))?;
        let architecture = declared.architecture.to_string();
        let policies: Vec<String> = (declared.snapshots.iter()).map(|_| name.clone()).collect();
        let spec = Spec {
            zone: &declared.zone.to_string(),
            machine_type: &declared.machine_type,
            architecture: &architecture,
            disk: declared.disk,
            policies: &policies,
        };
        let restore = declared.restore.as_ref().map(ToString::to_string);
        let digest;
        let disk = match &restore {
            Some(snapshot) => Disk::Snapshot(snapshot),
            None => {
                report(Stage::Enters(String::from("hashing the disk")));
                let (disk, hash) = digested(boot.image).await.map_err(&failed)?;
                digest = hash;
                Disk::Image {
                    disk,
                    digest: &digest,
                    importing: &self.importing,
                }
            }
        };
        let made = bounded(
            CREATION,
            client.insert_instance(host.name.as_str(), &spec, disk, volume, report),
        )
        .await
        .map_err(failed)?;
        Ok(InstanceState::of(&made.0, [&made.1]).zone + "/" + &name)
    }

    /// Deletes `held`, the instance of `project`, reporting the wait.
    async fn delete(
        &self,
        project: &str,
        held: &Held<Instance>,
        report: &mut (dyn FnMut(Stage) + Send),
    ) -> provider::Result<()> {
        let client = self.client(project, &format!("project `{project}`"))?;
        report(Stage::Enters(waiting("delete", held)));
        let deleted = Instance::delete(&client, held).await;
        deleted.map_err(|failure| failure.into_error(format!("instance `{}`", held.id)))
    }
}

#[async_trait]
impl Driver for Compute {
    fn kind(&self) -> &'static str {
        GOOGLE_CLOUD
    }

    /// Plans each host's instance; while a project does not answer, every host's is unavailable.
    async fn plan(&self, required: &Required) -> provider::Result<Machines> {
        let (mut instances, notes) = match self.instances(&required.hosts).await {
            Ok(read) => read,
            Err(error @ provider::Error::Unavailable { .. }) => {
                let error = Arc::new(error);
                let ours = (required.hosts.values()).filter(|host| {
                    (host.machine.as_ref()).is_some_and(|table| table.kind == GOOGLE_CLOUD)
                });
                let unavailable = ours.map(|host| (host.name.clone(), Arc::clone(&error)));
                return Ok(Machines {
                    unavailable: unavailable.collect(),
                    ..Machines::default()
                });
            }
            Err(error) => return Err(error),
        };
        let mut machines = Machines {
            notes,
            ..Machines::default()
        };
        for (name, host) in &required.hosts {
            let held = instances.remove(name.as_str());
            let ours = host
                .machine
                .as_ref()
                .is_some_and(|table| table.kind == GOOGLE_CLOUD);
            if !ours {
                if held.is_some() {
                    machines.notes.push(format!(
                        "instance of host `{name}`, no longer of kind `{GOOGLE_CLOUD}`, is left"
                    ));
                }
                continue;
            }
            if let Some(change) = self.change(host, held.as_ref())? {
                machines.changes.insert(name.clone(), change);
            }
        }
        for (host, (project, held)) in instances {
            let Ok(name) = host.parse::<Name>() else {
                continue;
            };
            let effect = Instance::effect(&held.key, &held.state, None);
            let change = Change {
                action: Action::Delete,
                object: format!("{GOOGLE_CLOUD}/{project}/instance/{host}"),
                differences: effect.into_iter().map(str::to_owned).collect(),
            };
            machines.changes.insert(name, change);
        }
        Ok(machines)
    }

    /// Makes `change` where the host's instance still needs it: a creation outright, which
    /// Compute refuses where the instance exists; any other change once the instances are read
    /// again.
    async fn apply(
        &self,
        required: &Required,
        host: &Name,
        change: &Change,
        boot: Option<Boot<'_>>,
        report: &mut (dyn FnMut(Stage) + Send),
    ) -> provider::Result<Outcome> {
        let declared = required.hosts.get(host);
        let outcome = |made: provider::Result<Option<String>>| match made {
            Ok(id) => Outcome::Done(id),
            Err(error) => Outcome::Failed(Box::new(error)),
        };
        let boot = || {
            boot.ok_or_else(|| provider::Error::Refused {
                what: format!("host `{host}`"),
                source: "no image to boot".into(),
            })
        };
        if let (Action::Create, Some(declared)) = (change.action, declared) {
            return Ok(outcome(
                async { self.create(declared, boot()?, report).await.map(Some) }.await,
            ));
        }
        let (mut instances, _) = self.instances(&required.hosts).await?;
        let held = instances.remove(host.as_str());
        let needed = match declared {
            Some(declared) => self.change(declared, held.as_ref())?,
            None => held.as_ref().map(|(project, _)| Change {
                action: Action::Delete,
                object: format!("{GOOGLE_CLOUD}/{project}/instance/{host}"),
                differences: Vec::new(),
            }),
        };
        if needed.as_ref().map(|needed| needed.action) != Some(change.action) {
            return Ok(Outcome::Left(String::from(
                "its instance no longer needs the change",
            )));
        }
        Ok(match (change.action, declared, held) {
            (Action::Update, Some(declared), Some((project, held))) => outcome(
                async {
                    let (table, client, _) = self.open(declared)?;
                    let wanted = wanted(&self.locket, &table, declared, &held.state);
                    report(Stage::Enters(waiting("update", &held)));
                    let updated = Instance::update(&client, &held, &wanted).await;
                    let updated = updated.map_err(|failure| {
                        failure.into_error(format!("instance `{}` of `{project}`", held.id))
                    })?;
                    Ok(Some(updated.id))
                }
                .await,
            ),
            (Action::Replace, Some(declared), Some((project, held))) => outcome(
                async {
                    let boot = boot()?;
                    self.delete(&project, &held, report).await?;
                    self.create(declared, boot, report).await.map(Some)
                }
                .await,
            ),
            (Action::Delete, None, Some((project, held))) => {
                outcome(self.delete(&project, &held, report).await.map(|()| None))
            }
            _ => Outcome::Left(String::from("its instance no longer needs the change")),
        })
    }

    /// Opens TCP to port 22 at the instance's external address.
    async fn reach(&self, host: &Host) -> provider::Result<Reach> {
        Err(provider::Error::Unreachable {
            host: host.name.clone(),
        })
    }

    /// Returns the output of the instance's first serial port, which its console writes to, as
    /// Compute Engine keeps its newest 1 MiB.
    async fn console(&self, host: &Host) -> provider::Result<String> {
        let (declared, client, name) = self.open(host)?;
        let console = client
            .serial_port_output(&declared.zone.to_string(), &name)
            .await;
        console.map_err(|failure| failure.into_error(format!("instance `{name}`")))
    }
}

/// Returns the state `host`'s instance, declared as `table` and held as `held`, is held to:
/// labelled `locket-reported` once labelled or once its host has reported.
fn wanted(
    locket: &Locket,
    table: &super::Host,
    host: &Host,
    held: &InstanceState,
) -> InstanceState {
    let reported = held.reported || host.reported == Some(true);
    InstanceState::declared(locket, table, Some(held), reported)
}

/// Returns what a change of `held` waits on: Compute Engine to `action` the instance.
fn waiting(action: &str, held: &Held<Instance>) -> String {
    format!(
        "waiting on Compute Engine to {action} instance `{}`",
        held.id
    )
}

/// Returns the failure of an I/O error on this machine.
fn unknown(error: &io::Error) -> Failure {
    Failure::Unknown(identity::Report::new(error).to_string())
}

/// Returns `image`'s disk, open for reading, and the digest of its contents: the first 32 hex
/// digits of its BLAKE3 hash, which name the image the project keeps.
async fn digested(image: &Image) -> Call<(File, String)> {
    let path = image.path.clone();
    let digest = move || -> io::Result<(File, String)> {
        let mut disk = File::open(&path)?;
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(&mut disk)?;
        disk.seek(SeekFrom::Start(0))?;
        let digest = hasher.finalize().to_hex()[..32].to_owned();
        Ok((disk, digest))
    };
    tokio::task::spawn_blocking(digest)
        .await
        .map_err(|error| Failure::Unknown(error.to_string()))?
        .map_err(|error| unknown(&error))
}

/// Returns `credential` on the FAT volume [`provider::volume`] writes, open, its path already
/// removed.
fn volume(credential: &Credential<identity::Host>) -> io::Result<File> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("volume");
    provider::volume(credential, &path)?;
    File::open(&path)
}
