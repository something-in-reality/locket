//! The Mac's guests for a single request, through the hypervisor's command line, which
//! `locket:kernel/proc` runs as the program [`HYPERVISOR`].

use infrastructure::disk::Stamp;
use infrastructure::image::Image;
use infrastructure::{Held, Kind};
use locket::Process;
use locket::proc::Command;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::machine::Machine;
use locket::schema::{Error, Result};
use wasip3::wit_bindgen::{StreamReader, StreamWriter};

use crate::guest::{self, Listed};

/// The hypervisor's command line: `services.hypervisor.command`, on the kernel's `PATH`.
const HYPERVISOR: &str = "hypervisor";

/// The bytes of zeros written at a time where the stamped disk skips them.
const ZEROS: u64 = 1 << 20;

/// The Mac, for a single request: the locket whose guests it applies.
#[derive(Debug)]
pub(crate) struct Mac {
    locket: Id<Locket>,
}

impl Mac {
    /// Returns the Mac's guests for the locket `locket`.
    pub(crate) fn new(locket: Id<Locket>) -> Mac {
        Mac { locket }
    }

    /// Returns each guest, with whether the locket applied it.
    async fn held(&self) -> Result<Vec<Held<Machine>>> {
        let printed = run(&["list", "--json"]).await?;
        let listed: Vec<Listed> = serde_json::from_slice(&printed).map_err(|error| {
            Error::Reject(format!(
                "invalid output of `{HYPERVISOR} list --json`: {error}"
            ))
        })?;
        Ok(guest::held(listed, &self.locket))
    }

    /// Returns the host of each guest the locket applied.
    pub(crate) async fn hosts(&self) -> Result<Vec<String>> {
        let held = self.held().await?.into_iter();
        Ok(held
            .filter(|held| held.owned)
            .map(|held| held.thing.host)
            .collect())
    }

    /// Creates the guest `machine` with `hypervisor apply --image -`, its standard input the
    /// decompressed `image` with the guest's credential on its ESP ([`Stamp`]). If the image
    /// fails before it ends, the program is stopped before its standard input ends, so no guest
    /// is created from part of a disk.
    async fn create(&self, machine: &Machine, image: StreamReader<u8>) -> Result<Machine> {
        let arguments = guest::apply(machine, &self.locket, true)?;
        let image = Image::new(image).await?;
        let (mut input, stdin) = wasip3::wit_stream::new::<u8>();
        let process = Process::fed(Command::new(HYPERVISOR, arguments), stdin).await?;
        if let Err(error) = feed(&mut input, image, &machine.credential).await {
            drop(process);
            return Err(error);
        }
        drop(input);
        exited(process.output().await)?;
        Ok(guest::applied(machine))
    }
}

/// Writes the disk read from `image` to `input`, with `credential` on its ESP. Stops early if the
/// reader of `input` is closed, as when the program exits without reading it.
async fn feed(
    input: &mut StreamWriter<u8>,
    mut image: Image<StreamReader<u8>>,
    credential: &[u8],
) -> Result<()> {
    let stamping =
        |error: std::io::Error| Error::Reject(format!("failed to write credential: {error}"));
    let mut stamp = Stamp::new(credential);
    let mut written = 0;
    while let Some(bytes) = image.next().await? {
        for (at, run) in stamp.take(bytes).map_err(stamping)? {
            let end = at + run.len() as u64;
            if !zeros(input, at - written).await || !input.write_all(run).await.is_empty() {
                return Ok(());
            }
            written = end;
        }
    }
    stamp.finish().map_err(stamping)?;
    zeros(input, image.size().saturating_sub(written)).await;
    Ok(())
}

/// Writes `count` zero bytes to `input`. Returns whether the reader took them all.
async fn zeros(input: &mut StreamWriter<u8>, mut count: u64) -> bool {
    while count > 0 {
        let length = count.min(ZEROS);
        let length = usize::try_from(length).expect("a run of zeros fits in memory");
        if !input.write_all(vec![0; length]).await.is_empty() {
            return false;
        }
        count -= length as u64;
    }
    true
}

/// Runs the hypervisor with `arguments` and standard input closed, and returns its standard
/// output.
async fn run(arguments: &[&str]) -> Result<Vec<u8>> {
    let arguments = arguments.iter().map(|&argument| argument.to_owned());
    let process = Process::start(Command::new(HYPERVISOR, arguments)).await?;
    exited(process.output().await)
}

/// Returns the standard output of a program that exited, or its failure as a rejection.
fn exited(output: std::result::Result<Vec<u8>, locket::schema::nix::Exited>) -> Result<Vec<u8>> {
    output.map_err(|exited| Error::Reject(exited.to_string()))
}

/// The Mac's guests. Each is created from the image in its request, changed by applying its
/// definition again, and deleted with `hypervisor delete`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Guests;

impl Kind for Guests {
    type Account = Mac;
    type Resource = Machine;
    type Content = StreamReader<u8>;

    fn resource(machine: &Machine) -> Resource {
        guest::resource(machine)
    }

    fn as_stated(held: &Machine, stated: &Machine) -> Machine {
        guest::as_stated(held, stated)
    }

    async fn list(mac: &Mac, stated: &[Machine]) -> Result<Vec<Held<Machine>>> {
        for machine in stated {
            guest::check(machine)?;
        }
        mac.held().await
    }

    async fn create(mac: &Mac, machine: &Machine, image: StreamReader<u8>) -> Result<Machine> {
        mac.create(machine, image).await
    }

    async fn update(mac: &Mac, _: &Machine, to: &Machine) -> Result<Machine> {
        let arguments = guest::apply(to, &mac.locket, false)?;
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        run(&arguments).await?;
        Ok(guest::applied(to))
    }

    async fn delete(_: &Mac, machine: &Machine) -> Result<()> {
        run(&["delete", &machine.host]).await.map(drop)
    }
}
