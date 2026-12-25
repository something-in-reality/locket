//! `hypervisor`: makes the guests of a Mac of the locket, each a directory of the app Hypervisor of the
//! Mac's user, with a disk and a `config.toml`.
//!
//! It starts a guest once, as it makes it: from then on its user decides when it runs, and a changed
//! `config.toml` counts from its next start. A guest is the locket's if its directory has the file
//! `.locket` with the locket's mark and the guest's name, so that a copy of a guest is its user's own.

use std::collections::BTreeMap;
use std::path::Path;

use controller::{Change, Controller, Facts, Found, Permit, Resources};
use locket::controller::Part;
use locket::filesystem::{create, directory, read, write_at};
use locket::schema::declaration::credential;
use locket::schema::kernel::Exit;
use locket::schema::setting::HOST;
use locket::schema::{Error, Name, Report, Result};
use locket::{Command, Process, key, setting};
use wasip3::filesystem::types::{Descriptor, ErrorCode, PathFlags};

use crate::guest::{Guest, List, State, Step, Wanted};

mod guest;

const HYPERVISOR: &str = "hypervisor";

const DISK: &str = "disk.raw";

const CONFIG: &str = "config.toml";

/// The file of a guest's directory that says whose the guest is.
const MARK: &str = ".locket";

struct Hypervisor;

controller::export!(Hypervisor);

impl Controller for Hypervisor {
    type Place = ();
    type Wanted = BTreeMap<String, Wanted>;
    type State = Guest;
    type Step = Step;

    async fn wanted(&self, part: &Part, _: &Facts) -> Result<BTreeMap<String, Self::Wanted>> {
        let mac: String = setting(HOST)?;
        let mut places = provider::wanted(part)?;
        let guests = places.remove(&mac).unwrap_or_default();
        Ok([(mac, guests)].into())
    }

    async fn open(&self, _: &str) -> Result<()> {
        Ok(())
    }

    /// Returns every guest that the hypervisor lists, and each other of `wanted` that has a disk.
    async fn find(&self, _: &(), wanted: &Self::Wanted) -> Result<Resources<Guest>> {
        let list = match list().await? {
            Some(list) => list,
            None if wanted.is_empty() => return Ok(Resources::new()),
            None => return Err(absent()),
        };
        let below = list.directory.clone();
        let opened = directory(&below).await?;
        let mut guests = list.guests();
        for name in wanted.keys().map(|resource| guest::name(resource)) {
            if !guests.contains_key(name) && has_disk(&opened, name).await? {
                let guest = Guest {
                    memory: None,
                    disk: None,
                    state: State::Off,
                };
                guests.insert(name.to_owned(), guest);
            }
        }
        let mut resources = Resources::new();
        for (name, state) in guests {
            let marked = read(&below, format!("{name}/{MARK}")).await?;
            let ours = marked == Some(mark(&name)?.into_bytes());
            resources.insert(format!("machine {name}"), Found { state, ours });
        }
        Ok(resources)
    }

    fn plan(wanted: &Self::Wanted, found: &Resources<Guest>) -> Vec<Change<Guest, Step>> {
        guest::plan(wanted, found)
    }

    async fn make(&self, _: &(), step: &Step, _: &Permit) -> Result<()> {
        let List { directory, .. } = list().await?.ok_or_else(absent)?;
        let output = |program, arguments: &[&str]| {
            Process::output(Command::new(program, arguments.iter().copied()))
        };
        match step {
            Step::Create(name, image) => {
                let host: Name = name.parse()?;
                let sealed = key::open::secret(credential(&host)).await?.ok_or_else(|| {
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
                    let (path, mark) = (format!("{name}/{MARK}"), mark(name)?);
                    Ok(locket::filesystem::write(&directory, path, mark.as_bytes()).await?)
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
            Step::Start(name) => {
                let started = output(HYPERVISOR, &["start", name]).await.map(drop);
                // Nothing starts it again: a guest that is off is as it was declared.
                started.map_err(|error| {
                    let why = Report::new(&error);
                    Error::Reject(format!("created, but does not start: {why}"))
                })
            }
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

/// The status with which a shell exits that finds no program, as `hypervisor` does on a Mac without the app.
const NOT_FOUND: Exit = Exit::Exited(127);

/// Returns what the hypervisor lists, or `None` on a Mac that does not have the app. It fails while the Mac's
/// user is not logged in, which may pass.
async fn list() -> Result<Option<List>> {
    listed(Process::output(Command::new(HYPERVISOR, ["list", "--json"])).await)
}

fn listed(printed: locket::Result<Vec<u8>>) -> Result<Option<List>> {
    match printed {
        Ok(printed) => List::read(&printed).map(Some),
        Err(locket::Error::Exited(exited)) if exited.status == NOT_FOUND => Ok(None),
        Err(error) => Err(retried(error)),
    }
}

/// Returns the error of a guest that is wanted before the Mac has the app, which comes with its system.
fn absent() -> Error {
    Error::Retry("the Mac does not have the app Hypervisor yet".to_owned())
}

/// Returns what the [`MARK`] of the guest `name` holds: the locket's mark, and the guest's name.
fn mark(name: &str) -> Result<String> {
    Ok(format!("{} {name}", provider::mark()?))
}

/// Returns whether the guest `name` has a disk in its directory below `guests`.
async fn has_disk(guests: &Descriptor, name: &str) -> Result<bool> {
    let disk = format!("{name}/{DISK}");
    match guests.stat_at(PathFlags::empty(), disk.clone()).await {
        Ok(_) => Ok(true),
        Err(ErrorCode::NoEntry | ErrorCode::NotDirectory) => Ok(false),
        Err(code) => Err(failed("read", &disk)(code)),
    }
}

/// Makes `file` of the guest `name`, below `guests`: `write` writes a hidden file beside it, which is given
/// to the owner of `guests`, the Mac's user, and renamed once it is whole.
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

/// Returns the function that makes an error of the failure of `operation` on the file at `path`.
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

#[cfg(test)]
mod tests {
    use locket::schema::nix::Exited;

    use super::*;

    #[test]
    fn a_mac_without_the_app_has_no_guest_and_any_other_failure_may_pass() {
        let exited = |status| {
            let program = HYPERVISOR.to_owned();
            let output = String::new();
            listed(Err(Exited {
                program,
                status,
                output,
            }
            .into()))
        };
        assert!(matches!(exited(NOT_FOUND), Ok(None)));
        assert!(matches!(exited(Exit::Exited(1)), Err(Error::Retry(_))));
        let list = listed(Ok(
            br#"{"directory":"/Users/user/.hypervisor","guests":[]}"#.to_vec(),
        ));
        let list = list.expect("a list").expect("the app is there");
        assert_eq!(list.directory, "/Users/user/.hypervisor");
    }
}
