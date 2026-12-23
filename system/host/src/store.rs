//! Access to the host's nix store: the paths it lacks ([`missing`]), copying them from another
//! store ([`copy`]), and the links that act as GC roots for the paths a component keeps.
//!
//! nix copies a store path from another machine by running a program on it and speaking to that
//! program, `nix-store --serve`, which describes the closure of the path and then sends each store
//! object that this store lacks. Each is added once it is whole, so a copy that is cut short
//! continues where it ended. nix would run the program through SSH. Here a call carries what the
//! two say: `locket:builder/store` to the builder, and `locket:builder/derivations` from a machine
//! that deploys.
//!
//! A controller keeps the paths it needs as links in its own directory of [`ROOTS`] ([`link`],
//! [`links`], [`unlink`]), each named as the thing whose path it leads to, such as `app site`.

use std::collections::BTreeMap;

use locket::filesystem::directory;
use locket::schema::Name;
use locket::schema::nix::{PublicKey, StorePath};
use locket::{Command, Process};
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wasip3::wit_stream;
use wit_bindgen::StreamReader;

use crate::error::failed;
use crate::log::{Child, NIX_OPTIONS, nix, output};
use crate::{Error, Result};

/// The program that queries the store, answers another store's copy.
pub const NIX_STORE: &str = "nix-store";

/// The most store paths given to one command, which keeps its arguments within the system's limit.
const BATCH: usize = 1024;

/// The directory of nix's GC roots, which a component that is `root` changes.
const GCROOTS: &str = "/nix/var/nix/gcroots";

/// The directory of locket's roots, with a directory for each controller.
pub const ROOTS: &str = "/nix/var/nix/gcroots/locket";

/// The program that prints where a link leads.
pub const READLINK: &str = "readlink";

/// Returns the command that runs [`NIX_STORE`] with `arguments`, with the log written as
/// `internal-json`, which a [`Child`] reads.
pub fn nix_store(arguments: impl IntoIterator<Item = impl Into<String>>) -> Command {
    let options = ["--log-format", "internal-json"].map(String::from);
    let arguments = arguments.into_iter().map(Into::into);
    Command::new(NIX_STORE, options.into_iter().chain(arguments))
}

/// Returns the command that performs `operation` on `paths`.
fn on(operation: &[&str], paths: &[StorePath]) -> Command {
    let operation = operation.iter().copied().map(String::from);
    nix_store(operation.chain(paths.iter().map(ToString::to_string)))
}

/// Parses the store paths printed in `stdout`, one per line.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a line that is not a store path.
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
///
/// # Errors
///
/// Returns the error of `nix-store --check-validity --print-invalid`.
pub async fn missing(paths: &[StorePath]) -> Result<Vec<StorePath>> {
    let mut missing = Vec::new();
    for batch in paths.chunks(BATCH) {
        let printed = output(on(&["--check-validity", "--print-invalid"], batch)).await?;
        missing.extend(self::paths(&printed)?);
    }
    Ok(missing)
}

/// The shell that runs [`COPY`], which every NixOS host and every Mac has.
const SH: &str = "/bin/sh";

/// Runs `nix copy` with the shell's arguments, from the store that the shell's standard input and
/// output lead to.
///
/// nix runs the program of a store at `ssh://localhost` itself, without SSH. The program here is a
/// second shell, which joins what nix writes to it and reads from it to the first shell's standard
/// output and input, as file descriptors 4 and 3. nix splits the program at each space, and has no
/// quotes, so its script has none:
///
/// ```sh
/// (cat <&3) 4>&- &    # the answers, to nix
/// exec >&4; cat       # what nix asks
/// ```
///
/// Each of the two ends as its input does. Neither holds the other's output open, so nix sees the
/// answers end where they are cut short, and the other store sees the end of what nix asks.
const COPY: &str = "exec 3<&0 4>&1 </dev/null >/dev/null; exec nix \"$@\" --from \
    'ssh://localhost?remote-program=/bin/sh%20-c%20(cat%3C%263)4%3E%26-%26exec%3E%264%3Bcat'";

/// Returns the command that copies `paths` ([`copy`]).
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

/// Starts copying `paths`, each with its closure, to the host's store, and returns nix and what it
/// asks of the other store, whose answers are `answered`: what `nix-store --serve` reads and
/// writes.
///
/// nix adds a store object only if its contents determine its path, or if it is signed: by
/// `trusted`, or where that is `None` by a key that the host's nix trusts. It fails at the first
/// that is neither, and where `answered` ends before the last object does.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the program does not start.
pub async fn copy(
    paths: &[StorePath],
    trusted: Option<&PublicKey>,
    answered: StreamReader<u8>,
) -> Result<(Child, StreamReader<u8>)> {
    Child::start(copying(paths, trusted), Some(answered)).await
}

/// Signs `path` and each path of its closure with `secret`, a key as nix writes it
/// ([`PublicKey::secret`]), which nix reads from its standard input alone.
///
/// # Errors
///
/// Returns the error of `nix store sign`.
pub async fn sign(path: &StorePath, secret: &str) -> Result<()> {
    let words = ["store", "sign", "--key-file", "/dev/stdin", "--recursive"];
    let command = nix(words.into_iter().chain([path.as_str()]));
    let (mut input, stdin) = wit_stream::new::<u8>();
    let (child, printed) = Child::start(command, Some(stdin)).await?;
    let written = async move {
        // nix that stops reading its key fails, which the program's exit reports.
        drop(input.write_all(secret.as_bytes().to_vec()).await);
    };
    let ((), _, signed) = futures::join!(written, printed.collect(), child.wait());
    signed
}

/// Makes the link `name` of `controller` lead to `path`, wherever it led before, so that nix's
/// garbage collector keeps the path and its closure. A derivation is kept as it is, and not built.
///
/// # Errors
///
/// Returns the error of `nix build --out-link`, which creates the directories.
pub async fn link(controller: &Name, name: &str, path: &StorePath) -> Result<()> {
    let link = format!("{ROOTS}/{controller}/{name}");
    output(nix(["build", "--out-link", &link, path.as_str()])).await?;
    Ok(())
}

/// Returns the path that each link of `controller` leads to, by the link's name.
///
/// # Errors
///
/// Returns the error of reading the directory or a link, and [`Error::Invalid`] for a link that
/// leads elsewhere than to a store path.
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

/// Removes the link `name` of `controller`, if there is one, so that nix's garbage collector may
/// delete the path it kept.
///
/// # Errors
///
/// Returns the error of removing the link.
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

/// Opens the directory of the links of `controller`, or returns `None` if it does not exist.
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

#[cfg(test)]
mod tests {
    use locket::schema::test::path;

    use super::*;

    #[test]
    fn a_copy_trusts_the_builders_key_alone() {
        let key = PublicKey::of("home-laptop".to_owned(), &[1; 32]);
        let paths = [path("system")];
        let words = copying(&paths, Some(&key)).arguments;
        let option = ["--option", "trusted-public-keys"].map(str::to_owned);
        let expected = [option.to_vec(), vec![key.to_string(), paths[0].to_string()]].concat();
        assert!(words.ends_with(&expected), "{words:?}");
    }
}
