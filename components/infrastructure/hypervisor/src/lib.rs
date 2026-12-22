//! `hypervisor`: makes the guests of a Mac of the locket.
//!
//! It runs on each Mac, and makes each machine whose `machine.hypervisor.host` is its own, as a
//! [`Maker`] whose one place is that Mac. The Mac's module installs the program `hypervisor`, which
//! keeps each guest as a directory and a launchd agent of the Mac's user, and which this component
//! runs: it lists the guests, defines one, and deletes one ([`guest`]).
//!
//! A new guest's disk is its platform's image with its host's credential written on it
//! ([`infrastructure::disk`]), sent to the program as it arrives, as a frame that no cut makes a
//! smaller disk ([`frame`]). The guest boots, reads its credential, and joins the locket. The image and
//! the credential are read only for a guest that does not exist.

use std::collections::BTreeMap;

use futures::future::join3;
use infrastructure::disk;
use locket::schema::declaration::{Image, credential};
use locket::schema::identity::{self, Id};
use locket::schema::setting::{HOST, LOCKET_ID};
use locket::schema::{Error, Name, Report, Result};
use locket::{Command, Declared, Process, key, setting};
use maker::{Change, Maker, Permit, Things};
use wasip3::wit_stream;

use crate::bindings::exports::locket::maker::look;
use crate::bindings::exports::wasi::cli::run;
use crate::frame::Frame;
use crate::guest::{Guest, Step, Wanted};

mod frame;
mod guest;

/// The program that runs the Mac's guests.
const HYPERVISOR: &str = "hypervisor";

/// The directory in which an older locket kept each guest's disk, by the guest's name.
const LEFT: &str = "/Library/Application Support/locket/guests";

/// The component, and the maker of the guests of its Mac.
struct Hypervisor;

impl run::Guest for Hypervisor {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = maker::run(Hypervisor).await;
        eprintln!("hypervisor stopped: {}", Report::new(&error));
        Err(())
    }
}

impl look::Guest for Hypervisor {
    async fn look(declaration: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        maker::look(Hypervisor, declaration).await
    }
}

impl Maker for Hypervisor {
    const NAME: Name = Name::from_static(HYPERVISOR);

    /// A guest may be the database's host.
    const WAITS: bool = false;

    type Wanted = BTreeMap<Name, Wanted>;
    type State = Guest;
    type Step = Step;

    /// Returns the guests that `declared` places on this Mac.
    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Self::Wanted>> {
        let (mac, locket): (String, String) = (setting(HOST)?, label()?);
        let hosts = declared.declaration.hosts.iter();
        let machines = hosts.filter_map(|(name, host)| Some((name, host.machine.as_ref()?)));
        let guests =
            machines.filter(|(_, machine)| machine.provider == Self::NAME && machine.place == mac);
        let guests = guests.map(|(name, machine)| {
            let wanted = Wanted::new(&machine.settings, machine.image.clone(), &locket)?;
            Ok((name.clone(), wanted))
        });
        let guests = guests.collect::<Result<_>>()?;
        Ok([(mac, guests)].into())
    }

    /// Returns every guest of this Mac.
    async fn find(&self, _: &str, _: &Self::Wanted) -> Result<Things<Guest>> {
        let locket = label()?;
        let command = Command::new(HYPERVISOR, ["list", "--json"]);
        let list = Process::output(command).await;
        // The Mac may not have installed the program yet.
        let list = list.map_err(|error| Error::Retry(Report::new(&error).to_string()))?;
        guest::listed(&list, &locket)
    }

    fn plan(wanted: &Self::Wanted, found: &Things<Guest>) -> Vec<Change<Step>> {
        guest::plan(wanted, found)
    }

    async fn make(&self, _: &str, step: &Step, _: &Permit) -> Result<()> {
        match step {
            Step::Create { name, wanted } => create(name, wanted).await,
            Step::Define { name, guest } => {
                let command = Command::new(HYPERVISOR, guest::apply(name, guest, false));
                let (process, stdout) = Process::start(command, None).await?;
                let (plan, exited) = futures::join!(stdout.collect(), process.wait());
                ended(&plan, exited)
            }
            Step::Delete(name) => {
                let deleted = Process::output(Command::new(HYPERVISOR, ["delete", name])).await;
                deleted.map(drop).map_err(retried)
            }
        }
    }
}

/// Makes the guest `name`, which has no disk, as `wanted`.
///
/// # Errors
///
/// Returns [`Error::Reject`] if an older locket left a disk of the guest, the declaration seals no
/// credential of its host, its image is not the one declared, or the hypervisor refuses it, and
/// [`Error::Retry`] if the image does not arrive, or the hypervisor fails.
async fn create(name: &str, wanted: &Wanted) -> Result<()> {
    unless_left(name).await?;
    let Wanted { guest, image } = wanted;
    let host: Name = name.parse()?;
    let sealed = key::open::open(credential(&host)).await?;
    let sealed = sealed
        .ok_or_else(|| Error::Reject(format!("the declaration has no credential of `{name}`")))?;
    let Image { url, digest } = image;
    let mut disk = disk::fetch(url, *digest, &sealed).await?;
    let command = Command::new(HYPERVISOR, guest::apply(name, guest, true));
    let (mut input, stdin) = wit_stream::new::<u8>();
    let (process, stdout) = Process::start(command, Some(stdin)).await?;
    // The frame ends only once the disk is whole. The hypervisor makes no disk of one cut short.
    let written = async move {
        let (mut frame, mut bytes) = Frame::new(disk.size());
        loop {
            if !input.write_all(bytes).await.is_empty() {
                // The hypervisor stopped reading, and its exit says why.
                return Ok(());
            }
            match disk.next().await? {
                Some(run) => bytes = frame.run(run),
                None => break,
            }
        }
        input.write_all(frame.finish()).await;
        Ok::<(), Error>(())
    };
    let (written, plan, exited) = join3(written, stdout.collect(), process.wait()).await;
    written?;
    ended(&plan, exited)
}

/// Returns the value of the label of this locket's guests: its id in z-base-32, as a cloud labels its
/// machines.
///
/// # Errors
///
/// Returns the errors of [`setting`].
fn label() -> Result<String> {
    let locket: Id<identity::Locket> = setting(LOCKET_ID)?;
    Ok(locket.to_z32())
}

/// Checks that an older locket left no disk of the guest `name`, whose owner would find an empty guest
/// in its place.
///
/// # Errors
///
/// Returns [`Error::Reject`] if it did.
async fn unless_left(name: &str) -> Result<()> {
    let path = format!("{LEFT}/{name}");
    match Process::output(Command::new("test", ["-e", &path])).await {
        Ok(_) => Err(Error::Reject(format!(
            "an older locket left the disk of `{name}` in `{path}`: move it to the hypervisor, or away"
        ))),
        Err(locket::Error::Exited(_)) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Returns the result of `hypervisor apply`, which printed `plan` and ended as `exited`: a change that it
/// refuses is refused, and any other failure may pass, as while nobody is logged in to the Mac.
fn ended(plan: &[u8], exited: locket::Result<()>) -> Result<()> {
    exited.map_err(|error| guest::refusal(plan).unwrap_or_else(|| retried(error)))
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
        path: ["../../../crates/locket/wit", "world.wit"],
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
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
        },
    });

    export!(Hypervisor with_types_in self);
}
