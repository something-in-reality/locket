//! The host's nix store: the paths that it lacks, copies from another store over a call,
//! signatures, and the links in [`ROOTS`] that keep a controller's paths from nix's garbage
//! collector, each named as its resource.

use std::collections::BTreeMap;

use locket::filesystem::directory;
use locket::schema::Name;
use locket::schema::declaration::System;
use locket::schema::nix::{PublicKey, StorePath};
use locket::types::Contents;
use locket::{Command, Process};
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wit_bindgen::StreamReader;

use crate::error::failed;
use crate::log::{self, NIX_OPTIONS, nix, output};
use crate::{Error, Result};

pub const NIX_STORE: &str = "nix-store";

/// The most store paths given to one command, whose arguments the system limits.
const BATCH: usize = 1024;

const GCROOTS: &str = "/nix/var/nix/gcroots";

/// The directory of the links, with a directory for each controller.
pub const ROOTS: &str = "/nix/var/nix/gcroots/locket";

pub const READLINK: &str = "readlink";

/// Returns the command that runs `nix-store` with `arguments`, and writes nix's log.
pub fn nix_store(arguments: impl IntoIterator<Item = impl Into<String>>) -> Command {
    let options = ["--log-format", "internal-json"].map(String::from);
    let arguments = arguments.into_iter().map(Into::into);
    Command::new(NIX_STORE, options.into_iter().chain(arguments))
}

fn on(operation: &[&str], paths: &[StorePath]) -> Command {
    let operation = operation.iter().copied().map(String::from);
    nix_store(operation.chain(paths.iter().map(ToString::to_string)))
}

/// Parses the store paths in `stdout`, one on each line.
pub fn paths(stdout: &[u8]) -> Result<Vec<StorePath>> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.parse().map_err(|_| Error::Invalid {
                what: "store path",
                value: line.to_owned(),
            })
        })
        .collect()
}

/// Returns the paths in `paths` that are not in the store.
pub async fn missing(paths: &[StorePath]) -> Result<Vec<StorePath>> {
    let mut missing = Vec::new();
    for batch in paths.chunks(BATCH) {
        let printed = output(on(&["--check-validity", "--print-invalid"], batch)).await?;
        missing.extend(self::paths(&printed)?);
    }
    Ok(missing)
}

const SH: &str = "/bin/sh";

/// Runs `nix copy` with the shell's arguments, from the store that the shell's standard input and
/// output lead to. nix runs the program of a store at `ssh://localhost` itself, without SSH, and
/// splits it at each space, with no quotes. Here that is a second shell, which joins nix to the
/// input and output of the first, its file descriptors 3 and 4:
///
/// ```sh
/// (cat <&3) 4>&- &    # the answers, to nix
/// exec >&4; cat       # what nix asks
/// ```
///
/// Neither holds the other's output open, so nix sees the answers end where they are cut short, and
/// the other store the end of what nix asks. The first holds standard error open until its
/// input ends, as it does once nix has exited.
const COPY: &str = "exec 3<&0 4>&1 </dev/null >/dev/null; exec nix \"$@\" --from \
    'ssh://localhost?remote-program=/bin/sh%20-c%20(cat%3C%263)4%3E%26-%26exec%3E%264%3Bcat'";

fn copying(paths: &[StorePath], trusted: Option<&PublicKey>) -> Command {
    let trusted = trusted.map(|key| {
        let option = ["--option", "trusted-public-keys"].map(str::to_owned);
        option.into_iter().chain([key.to_string()])
    });
    let words = ["-c", COPY, SH].into_iter().chain(NIX_OPTIONS);
    let words = words.chain(["copy"]).map(str::to_owned);
    let words = words.chain(trusted.into_iter().flatten());
    Command::new(SH, words.chain(paths.iter().map(ToString::to_string)))
}

/// Starts copying `paths`, with their closures, and returns nix and what it asks of the other
/// store's `nix-store --serve`, whose answers are `answered`. What its contents do not determine
/// must be signed by `trusted`, or by a key that the host's nix trusts where that is `None`.
pub async fn copy(
    paths: &[StorePath],
    trusted: Option<&PublicKey>,
    answered: Contents,
) -> Result<(Process, StreamReader<u8>)> {
    log::start(copying(paths, trusted), Some(answered)).await
}

/// Builds the path of `system`, unless it is in the store, from its derivation, which then must be there.
pub async fn realise(system: &System) -> Result<()> {
    let System { path, derivation } = system;
    if missing(std::slice::from_ref(path)).await?.is_empty() {
        return Ok(());
    }
    if !missing(std::slice::from_ref(derivation)).await?.is_empty() {
        return Err(Error::Uncopied(derivation.clone()));
    }
    let outputs = format!("{derivation}^*");
    let command = ["build", "--no-link", "--print-out-paths", &outputs];
    let printed = output(nix(command)).await?;
    if !paths(&printed)?.contains(path) {
        return Err(Error::Unnamed(path.clone()));
    }
    Ok(())
}

/// Signs `path` and its closure with `secret`, a key as nix writes it, which nix reads from its
/// standard input alone.
pub async fn sign(path: &StorePath, secret: &str) -> Result<()> {
    let words = ["store", "sign", "--key-file", "/dev/stdin", "--recursive"];
    let command = nix(words.into_iter().chain([path.as_str()]));
    let (stdin, mut input) = locket::Contents::writer();
    let (nix, printed) = log::start(command, Some(stdin.into_parts())).await?;
    let written = async move {
        // Where nix stops reading its key, its exit says why.
        drop(input.write(secret.as_bytes().to_vec()).await);
        input.finish().await;
    };
    let ((), signed) = futures::join!(written, nix.read(printed));
    signed?;
    Ok(())
}

/// Makes the link `name` of `controller` lead to `path`, wherever it led before. A derivation is
/// kept as it is, and not built.
pub async fn link(controller: &Name, name: &str, path: &StorePath) -> Result<()> {
    let link = format!("{ROOTS}/{controller}/{name}");
    output(nix(["build", "--out-link", &link, path.as_str()])).await?;
    Ok(())
}

/// Returns the path that each link of `controller` leads to, by the link's name.
pub async fn links(controller: &Name) -> Result<BTreeMap<String, StorePath>> {
    let Some(directory) = opened(controller).await? else {
        return Ok(BTreeMap::new());
    };
    let (listed, end) = directory.read_directory();
    let listed = listed.collect().await;
    let ended = end.await;
    ended.map_err(|code| failed("read", format!("{ROOTS}/{controller}"), code))?;
    // nix writes a link beside its place, and moves it there.
    let listed = listed.into_iter().map(|entry| entry.name);
    let names: Vec<String> = listed.filter(|name| !name.contains(".tmp-")).collect();
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let links = names
        .iter()
        .map(|name| format!("{ROOTS}/{controller}/{name}"));
    let printed = Process::output(Command::new(READLINK, links)).await?;
    Ok(names.into_iter().zip(paths(&printed)?).collect())
}

/// Removes the link `name` of `controller`, if there is one.
pub async fn unlink(controller: &Name, name: &str) -> Result<()> {
    let Some(directory) = opened(controller).await? else {
        return Ok(());
    };
    match directory.unlink_file_at(name.to_owned()).await {
        Ok(()) | Err(ErrorCode::NoEntry) => Ok(()),
        Err(code) => Err(failed(
            "remove",
            format!("{ROOTS}/{controller}/{name}"),
            code,
        )),
    }
}

async fn opened(controller: &Name) -> Result<Option<Descriptor>> {
    let opened = directory(GCROOTS)
        .await?
        .open_at(
            PathFlags::empty(),
            format!("locket/{controller}"),
            OpenFlags::DIRECTORY,
            DescriptorFlags::READ | DescriptorFlags::MUTATE_DIRECTORY,
        )
        .await;
    match opened {
        Ok(links) => Ok(Some(links)),
        Err(ErrorCode::NoEntry) => Ok(None),
        Err(code) => Err(failed("open", format!("{ROOTS}/{controller}"), code)),
    }
}
