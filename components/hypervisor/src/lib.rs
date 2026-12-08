//! `hypervisor`: makes and deletes a Mac's guests.
//!
//! It runs in the `locket` process on the operator's Mac. It is granted `filesystem` write of
//! the directory of the Mac's guests, which the Mac's nix-darwin module keeps readable by the
//! user who runs the hypervisor alone, and `locket:blob/client`, through which it reads the
//! image. It has no setting of its own.
//!
//! A guest is made by writing its disk in its own directory of the guests' directory: the
//! image decompressed, with the guest's credential on its ESP. The Mac's system runs a guest
//! once its disk exists; what the guest is, its memory and its disk's size, is the Mac's
//! module's. A guest is deleted with its directory. A guest has no address.

use std::fs;
use std::path::{Path, PathBuf};

use locket::Principal;
use locket::machine::Machine;
use locket::provider::{Change, Outcome, Request, Response};
use provider::image::Image;
use provider::{Account, Failure};

use crate::guest::{DISK, Disk, MADE, Made, PART};

mod guest;

locket::component! {
    "locket:machine/handler" => machines,
}

/// Handles a request of `locket:machine`.
async fn machines(_principal: Principal, request: Request<Machine>) -> locket::Result<Response<Machine>> {
    provider::handle(&Hypervisor::new()?, request).await
}

/// The Mac's guests, for one request: their directory, and the locket's mark.
#[derive(Debug)]
struct Hypervisor {
    guests: PathBuf,
    mark: String,
}

impl Hypervisor {
    /// Returns the guests in the one directory the component is granted.
    fn new() -> locket::Result<Hypervisor> {
        let (_, guests) = wasip3::filesystem::preopens::get_directories()
            .into_iter()
            .next()
            .ok_or_else(|| locket::Error::Reject("no directory of guests is granted".into()))?;
        Ok(Hypervisor {
            guests: guests.into(),
            mark: provider::mark(&provider::setting(locket::setting::LOCKET)?),
        })
    }

    /// Makes the guest `machine`, and returns it as made.
    async fn make(&self, machine: Machine) -> Result<Machine, Failure> {
        let directory = self.guests.join(&machine.host);
        let writing = |error| failed("write the disk of", &machine.host, error);
        if directory.join(DISK).exists() {
            return Err(Failure::Refused(format!("guest `{}` has a disk", machine.host)));
        }
        fs::create_dir_all(&directory).map_err(writing)?;
        let mut image = Image::open(&WORLD, &machine.image).await?;
        let part = directory.join(PART);
        let mut disk = Disk::create(&part).map_err(writing)?;
        while let Some(bytes) = image.next().await? {
            disk.write(bytes).map_err(writing)?;
        }
        disk.finish(image.size(), &machine.credential).map_err(writing)?;
        let made = Made::of(&machine, &self.mark);
        let json = serde_json::to_vec(&made).expect("what a guest is made as serializes to JSON");
        fs::write(directory.join(MADE), json).map_err(writing)?;
        fs::hard_link(&part, directory.join(DISK)).map_err(writing)?;
        fs::remove_file(&part).map_err(writing)?;
        Ok(made.machine(machine.host))
    }

    /// Deletes the guest `host` with its directory, where the locket made it.
    fn delete(&self, host: &str) -> Result<(), Failure> {
        let directory = self.guests.join(host);
        let made = match fs::read(directory.join(MADE)) {
            Ok(made) => made,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(failed("read", host, error)),
        };
        let made: Made = serde_json::from_slice(&made)
            .map_err(|_| Failure::Refused(format!("guest `{host}` is marked unreadably")))?;
        if made.mark != self.mark {
            return Err(Failure::Refused(format!("guest `{host}` is another locket's")));
        }
        fs::remove_dir_all(&directory).map_err(|error| failed("delete", host, error))
    }
}

/// Returns the failure of an operation, `action` the guest `host`, that failed with `error`.
fn failed(action: &str, host: &str, error: std::io::Error) -> Failure {
    Failure::Refused(format!("failed to {action} guest `{host}`: {error}"))
}

/// Returns the guests of `guests` the locket marked `mark` made.
fn held(guests: &Path, mark: &str) -> Result<Vec<Machine>, Failure> {
    guest::held(guests, mark)
        .map_err(|error| Failure::Refused(format!("failed to read `{}`: {error}", guests.display())))
}

impl Account<Machine> for Hypervisor {
    async fn plan(&self, stated: Vec<Machine>) -> Result<Vec<Change<Machine>>, Failure> {
        guest::plan(stated, held(&self.guests, &self.mark)?)
    }

    async fn apply(&self, change: Change<Machine>) -> Result<Outcome<Machine>, Failure> {
        match change {
            Change::Create(machine) => Ok(Outcome::Made(self.make(machine).await?)),
            Change::Update { to, .. } => Err(Failure::Refused(format!(
                "guest `{}` is made once, and its Mac's system changes it",
                to.host
            ))),
            Change::Delete(machine) => {
                self.delete(&machine.host)?;
                Ok(Outcome::Deleted)
            }
        }
    }
}
