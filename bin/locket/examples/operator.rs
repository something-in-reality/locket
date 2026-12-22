//! The operator of the test that boots a machine (`nix/switching.nix`), run on that machine: what
//! a deploy does with a declaration, for a machine that has no nix evaluation of its own.
//!
//! - `operator install <relay> <credential>` creates a key, and writes the credential of the
//!   machine, which its host file names, with the relay at `<relay>`.
//! - `operator declare <serial> <printed>` computes the declaration of `<serial>` from the flake's
//!   `locket` in the file `<printed>`, signs it, sends it to the machine's `locketd`, and publishes
//!   it.
//! - `operator follow <serial>` prints each stage that the machine recorded of its switch to the
//!   declaration of `<serial>`, one to a line, until the switch ends.
//!
//! The release is the directory that `LOCKET_COMPONENTS` names.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use bytes::Bytes;
use cli::Release;
use database::{Client, Database};
use futures::{StreamExt as _, stream};
use identity::{Credential, Names, RelayUrl, Root, Seed};
use kernel::{Directories, Kernel};
use manifest::{Files, HostFile, Manifest, Printed};
use schema::database::{Database as _, Item, Put, Start, Topic};
use schema::declaration::Envelope;
use schema::kernel::Declare;
use schema::nix::{Stage, Switch};
use schema::{Event as _, Principal, Transient as _, native};
use tokio::time::{Instant, sleep};

/// The operator's directory: the key, the relay, and the state of the operator's kernel, which
/// stores the newest declaration.
const DIRECTORY: &str = "/persist/operator";

/// How long a request is sent again while its error is transient.
const WITHIN: Duration = Duration::from_secs(120);

#[tokio::main]
async fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        ["install", relay, credential] => install(relay, Path::new(credential)),
        ["declare", serial, printed] => declare(serial.parse()?, Path::new(printed)).await,
        ["follow", serial] => follow(serial.parse()?).await,
        _ => bail!("unknown arguments {arguments:?}"),
    }
}

/// Creates the key, and writes the credential of the machine at `credential`.
fn install(relay: &str, credential: &Path) -> Result<()> {
    let directory = Path::new(DIRECTORY);
    std::fs::create_dir_all(directory)?;
    std::fs::write(directory.join("relay"), relay)?;
    let root = Seed::<Root>::create_new(directory.join("key"))?;
    let HostFile { locket, host, .. } = machine()?;
    let written = Credential::new(&root, Names { locket, host }, Some(relay.parse()?));
    if let Some(parent) = credential.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(credential, written.to_bytes())?;
    Ok(())
}

/// Signs the declaration of `serial` computed from `printed`, hands it to the machine, and
/// publishes it.
async fn declare(serial: u64, printed: &Path) -> Result<()> {
    let root = root()?;
    let printed: Printed = serde_json::from_slice(&std::fs::read(printed)?)?;
    let files = Files::new(printed.lockets.clone(), [])?;
    let locket = files.locket(None)?;
    let components = std::env::var_os("LOCKET_COMPONENTS").context("no `LOCKET_COMPONENTS`")?;
    let components = components.into();
    let release = Release { components }.definitions()?;
    let apps = BTreeMap::new();
    let manifest = Manifest::new(&files, locket, &release, &printed, &apps);
    let declared = manifest.declare(&root, &BTreeMap::new())?;
    let mut declaration = declared.declaration(&root, &[])?;
    declaration.serial = serial;
    let signed = Envelope::seal(&declaration, &root.child(&declaration.locket));

    let kernel = operator(&root).await?;
    kernel.declare(signed.clone())?;
    let declare = Declare::from(signed);
    let host = machine()?.host;
    retried(schema::Error::is_transient, async || {
        let (sender, target) = (native::KERNEL, native::KERNEL);
        let sent = kernel.request(&sender, Some(&host), &target, declare.clone());
        sent.await.map(|_| ())
    })
    .await
    .map_err(|error| anyhow!(error).context("the machine did not accept the declaration"))?;
    let database = client(&kernel)?;
    retried(database::Error::is_transient, async || {
        let body = Bytes::from(declare.body.clone());
        let put = Put {
            key: None,
            value: Some(schema::encode(&declare.envelope)),
            body: Some(stream::iter([Ok(body)]).boxed()),
            expected: None,
        };
        database
            .append(&Envelope::TOPIC, vec![put])
            .await
            .map(|_| ())
    })
    .await
    .context("the declaration was not published")?;
    kernel.stop().await;
    Ok(())
}

/// Prints each stage of the machine's switch to the declaration of `serial`, until it ends.
async fn follow(serial: u64) -> Result<()> {
    let kernel = operator(&root()?).await?;
    let host = machine()?.host;
    let switches = Topic::<Switch, Client>::from(client(&kernel)?);
    let mut switches = switches.subscribe_key(&host, Start::All).await?;
    while let Some(item) = switches.next().await {
        let Item::Event(event) = item? else { continue };
        let Some(switch) = event.decode::<Switch>()?.value else {
            continue;
        };
        if switch.serial == serial {
            println!("{:?}", switch.stage);
            if matches!(switch.stage, Stage::Done(_)) {
                kernel.stop().await;
                return Ok(());
            }
        }
    }
    bail!("the subscription ended before the switch")
}

/// Returns the machine's host file.
fn machine() -> Result<HostFile> {
    Ok(std::fs::read_to_string(HostFile::PATH)?.parse()?)
}

/// Returns the key.
fn root() -> Result<Seed<Root>> {
    Ok(Seed::read(Path::new(DIRECTORY).join("key"))?)
}

/// Starts the operator's kernel, as the command starts it, with no component but `database`.
async fn operator(root: &Seed<Root>) -> Result<Kernel> {
    let directory = Path::new(DIRECTORY);
    let relay: RelayUrl = std::fs::read_to_string(directory.join("relay"))?.parse()?;
    let locket = machine()?.locket;
    let seed = root.child(&locket);
    let endpoint = net::Endpoint::builder(seed.endpoint_key())
        .relay(Some(relay.clone()))
        .bind()
        .await?;
    let directories = Directories {
        root: "/".into(),
        state: directory.join("state"),
    };
    let kernel = Kernel::operator(locket, seed, Some(relay), [], endpoint, directories);
    let kernel = kernel.native(native::DATABASE, Database::new);
    Ok(kernel.start().await?)
}

/// Returns the database as the operator accesses it from `kernel`.
fn client(kernel: &Kernel) -> Result<Client> {
    let database = kernel.native::<Database>(&native::DATABASE);
    let database = database.context("the operator's kernel has no database")?;
    Ok(database.client(Principal::Operator))
}

/// Returns the result of `attempt`, made again each second for [`WITHIN`] while its error is
/// `transient`.
async fn retried<T, E>(
    transient: impl Fn(&E) -> bool,
    attempt: impl AsyncFn() -> Result<T, E>,
) -> Result<T, E> {
    let deadline = Instant::now() + WITHIN;
    loop {
        match attempt().await {
            Err(error) if transient(&error) && Instant::now() < deadline => {
                sleep(Duration::from_secs(1)).await;
            }
            ended => return ended,
        }
    }
}
