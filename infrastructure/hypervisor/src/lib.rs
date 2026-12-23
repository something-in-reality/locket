//! `hypervisor`: makes the guests of a Mac of the locket.
//!
//! It runs on each Mac, and makes each machine whose `machine.hypervisor.host` is its own, as a
//! [`Controller`] whose one place is that Mac. The Mac has Hypervisor, an app of its user's, which runs
//! a guest from a directory of the guest's name with two files, `disk.raw` and `config.toml`, and whose
//! program `hypervisor` lists, starts and stops guests.
//!
//! A new guest's disk is its platform's image with its host's credential written on it
//! ([`provider::disk`]). It is written beside its place as it arrives, and renamed once it is whole and
//! its image is the one declared; then the guest's `config.toml` is written, and the guest is started.
//! It boots, reads its credential, and joins the locket. This is the one time that the controller
//! starts a guest: its user decides when it runs, and it has a changed `config.toml` from its next
//! start.
//!
//! Hypervisor knows nothing of who made a guest. It is the locket's if this controller made it, as its
//! newest event says ([`Controller::ADOPTS`]), and only then is it deleted.

use std::collections::BTreeMap;
use std::path::Path;

use controller::{Change, Controller, Found, Permit, Things};
use locket::filesystem::{create, directory, read, write_at};
use locket::schema::declaration::credential;
use locket::schema::setting::HOST;
use locket::schema::{Error, Name, Report, Result};
use locket::{Command, Declared, Process, key, setting};
use provider::disk;
use wasip3::filesystem::types::{Descriptor, ErrorCode, PathFlags};

use crate::bindings::exports::locket::controller::look;
use crate::bindings::exports::wasi::cli::run;
use crate::guest::{Guest, List, State, Step, Wanted};

mod guest;

/// The program that runs the Mac's guests.
const HYPERVISOR: &str = "hypervisor";

/// A guest's disk, in its directory.
const DISK: &str = "disk.raw";

/// The file that configures a guest, in its directory.
const CONFIG: &str = "config.toml";

/// The component, and the controller of the guests of its Mac.
struct Hypervisor;

impl run::Guest for Hypervisor {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = controller::run(Hypervisor).await;
        eprintln!("hypervisor stopped: {}", Report::new(&error));
        Err(())
    }
}

impl look::Guest for Hypervisor {
    async fn look(declaration: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        controller::look(Hypervisor, declaration).await
    }
}

impl Controller for Hypervisor {
    const NAME: Name = Name::from_static(HYPERVISOR);

    /// A guest may be the database's host.
    const WAITS: bool = false;

    /// A person's own guest is not the locket's because a declaration names it.
    const ADOPTS: bool = false;

    type Wanted = BTreeMap<Name, Wanted>;
    type State = Guest;
    type Step = Step;

    /// Returns the guests that `declared` places on this Mac.
    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Self::Wanted>> {
        let mac: String = setting(HOST)?;
        let hosts = declared.declaration.hosts.iter();
        let machines = hosts.filter_map(|(name, host)| Some((name, host.machine.as_ref()?)));
        let guests =
            machines.filter(|(_, machine)| machine.provider == Self::NAME && machine.place == mac);
        let guests = guests.map(|(name, machine)| {
            let settings = provider::settings(&guest::thing(name.as_str()), &machine.settings)?;
            let image = machine.image.clone();
            Ok((name.clone(), Wanted { settings, image }))
        });
        let guests = guests.collect::<Result<_>>()?;
        Ok([(mac, guests)].into())
    }

    /// Returns every guest that the hypervisor lists, and each other of `wanted` that has a disk.
    async fn find(&self, _: &str, wanted: &Self::Wanted) -> Result<Things<Guest>> {
        let list = list().await?;
        let guests = directory(&list.directory).await?;
        let mut things = list.things();
        for name in wanted.keys() {
            let thing = guest::thing(name.as_str());
            if !things.contains_key(&thing) && has_disk(&guests, name.as_str()).await? {
                let guest = Guest {
                    memory: None,
                    disk: None,
                    state: State::Off,
                };
                things.insert(thing, Found::unmarked(guest));
            }
        }
        Ok(things)
    }

    fn plan(wanted: &Self::Wanted, found: &Things<Guest>) -> Vec<Change<Step>> {
        guest::plan(wanted, found)
    }

    async fn make(&self, _: &str, step: &Step, _: &Permit) -> Result<()> {
        let List { directory, .. } = list().await?;
        let output = |program, arguments: &[&str]| {
            Process::output(Command::new(program, arguments.iter().copied()))
        };
        match step {
            Step::Create(name, image) => {
                let host: Name = name.parse()?;
                let sealed = key::open::open(credential(&host)).await?.ok_or_else(|| {
                    Error::Reject(format!("the declaration has no credential of `{name}`"))
                })?;
                let mut disk = disk::fetch(&image.url, image.digest, &sealed).await?;
                place(&directory, name, DISK, async |file: &Descriptor| {
                    file.set_size(disk.size())
                        .await
                        .map_err(failed("write", name))?;
                    while let Some((at, run)) = disk.next().await? {
                        write_at(file, at, run)
                            .await
                            .map_err(failed("write", name))?;
                    }
                    let guests = locket::filesystem::directory(&directory).await?;
                    if has_disk(&guests, name).await? {
                        let there = format!("`{directory}/{name}/{DISK}` is there, and stays");
                        return Err(Error::Reject(there));
                    }
                    Ok(())
                })
                .await
            }
            Step::Configure(name, settings) => {
                let path = format!("{name}/{CONFIG}");
                let file = read(&directory, &path).await?.unwrap_or_default();
                let file = str::from_utf8(&file).map_err(|error| error.to_string());
                let file = file.and_then(|file| {
                    let written = settings.write(file);
                    written.map_err(|error| error.to_string())
                });
                let file = file.map_err(|error| {
                    Error::Reject(format!("`{directory}/{path}` does not read: {error}"))
                })?;
                place(&directory, name, CONFIG, async |opened: &Descriptor| {
                    let written = write_at(opened, 0, file.into_bytes()).await;
                    written.map_err(failed("write", name))
                })
                .await
            }
            Step::Start(name) => Ok(output(HYPERVISOR, &["start", name]).await.map(drop)?),
            Step::Delete(name) => {
                output(HYPERVISOR, &["stop", name]).await.map_err(retried)?;
                // The disk goes first, so that what is left of a directory is never a guest.
                let guest = format!("{directory}/{name}");
                let disk = format!("{guest}/{DISK}");
                Ok(output("rm", &["-rf", &disk, &guest]).await.map(drop)?)
            }
        }
    }
}

/// Returns what the hypervisor lists.
///
/// # Errors
///
/// Returns [`Error::Retry`] where the program fails, as while the Mac's user is not logged in.
async fn list() -> Result<List> {
    let printed = Process::output(Command::new(HYPERVISOR, ["list", "--json"])).await;
    List::read(&printed.map_err(retried)?)
}

/// Returns whether the guest `name` has a disk in its directory below `guests`.
///
/// # Errors
///
/// Returns the failure of the file where it cannot be told.
async fn has_disk(guests: &Descriptor, name: &str) -> Result<bool> {
    let disk = format!("{name}/{DISK}");
    match guests.stat_at(PathFlags::empty(), disk.clone()).await {
        Ok(_) => Ok(true),
        Err(ErrorCode::NoEntry | ErrorCode::NotDirectory) => Ok(false),
        Err(code) => Err(failed("read", &disk)(code)),
    }
}

/// Makes `file` in the directory of the guest `name`, below `guests`. `write` writes it to a hidden file
/// beside it, which is given to the owner of `guests`, as the guest's directory is, and renamed.
///
/// # Errors
///
/// Returns the errors of `write`, of the files and of the programs.
async fn place(
    guests: &str,
    name: &str,
    file: &str,
    write: impl AsyncFnOnce(&Descriptor) -> Result<()>,
) -> Result<()> {
    let hidden = format!("{name}/.{file}");
    let opened = create(guests, &hidden).await?;
    write(&opened).await?;
    opened.sync().await.map_err(failed("write", &hidden))?;
    drop(opened);
    let owner = Process::output(Command::new("stat", ["-f", "%u:%g", guests])).await?;
    let owner = String::from_utf8_lossy(&owner).trim().to_owned();
    let owned = [name, &hidden].map(|path| format!("{guests}/{path}"));
    let arguments = ["-h".to_owned(), owner].into_iter().chain(owned);
    Process::output(Command::new("chown", arguments)).await?;
    let guests = directory(guests).await?;
    let renamed = guests.rename_at(hidden, &guests, format!("{name}/{file}"));
    renamed.await.map_err(failed("write", name))
}

/// Returns the function that makes an error of the failure of `operation` on a file at `path`.
fn failed(operation: &'static str, path: &str) -> impl Fn(ErrorCode) -> Error {
    move |code| {
        let error = locket::Error::Filesystem {
            operation,
            path: Path::new(path).to_owned(),
            code,
        };
        error.into()
    }
}

/// Returns `error` as one that may pass.
fn retried(error: locket::Error) -> Error {
    Error::Retry(Report::new(&error).to_string())
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Hypervisor`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Hypervisor;

    wit_bindgen::generate!({
        path: ["../../core/locket/wit", "world.wit"],
        world: "locket:hypervisor-component/hypervisor",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:programs/unsafe@3.0.0": ::locket::programs,
            "locket:key/open@3.0.0": ::locket::key::open,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
        },
    });

    export!(Hypervisor with_types_in self);
}
