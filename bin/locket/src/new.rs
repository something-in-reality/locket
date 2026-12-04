//! `locket new [NAME]`: a locket started here, `locket.toml`, or one added to the chain here,
//! `chain/<NAME>.toml`; and `locket new chain`, which makes the single locket here a chain by
//! moving its file and lock into `chain/`. Starting a locket creates the key when there is none,
//! and never replaces one.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use declaration::{CHAIN, LOCKET};
use identity::{Name, Root, Seed};

use crate::settings::{self, Settings};

/// What a new locket's file holds: its name in `locket.toml`, the nixpkgs its hosts build from,
/// and commented, the state version of each class of host, the store hosts, and the shape of a
/// host, which states its modules and users.
fn template(name: Option<&Name>) -> String {
    let name = name
        .map(|name| format!("name    = \"{name}\"\n"))
        .unwrap_or_default();
    format!(
        "[locket]\n{name}nixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
         # The release each class's first host is installed with; `deploy` tells it.\n\
         # state-version = {{ nixos = \"26.11\" }}\n\
         # The hosts that hold the log and the blob store; the first leads the log.\n\
         # store   = [\"server\"]\n\
         #\n# [hosts.server]\n# system  = \"x86_64-linux\"\n\
         # modules = [\"base\"]\n# users   = [\"alice\"]\n"
    )
}

/// What `locket new` changes, decided from where it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum New {
    /// Writes `locket.toml` at the directory, naming the locket.
    Single(PathBuf, Name),
    /// Writes `chain/<name>.toml` at the chain's top.
    Chained(PathBuf, Name),
    /// Moves the single locket at the top into `chain/`.
    Chain(PathBuf),
}

/// Starts or adds locket `name`, or makes the locket here a chain, as [`decide`] decides, and
/// creates the key when a locket is started and there is none.
pub(crate) fn run(settings: &Settings, name: Option<Name>) -> Result<()> {
    create(&settings.start(Path::new("."))?, name, &settings::key()?)
}

/// Runs `locket new [name]` at `start`, with the key at `key`.
fn create(start: &Path, name: Option<Name>, key: &Path) -> Result<()> {
    match decide(start, name)? {
        New::Chain(top) => {
            let (from, to) = chain(&top)?;
            eprintln!("moved {} to {}", from.display(), to.display());
        }
        New::Single(top, name) => {
            write(&top.join(LOCKET), &template(Some(&name)))?;
            eprintln!("wrote {LOCKET} for locket `{name}`");
            self::key(key)?;
        }
        New::Chained(top, name) => {
            let file = declaration::chained(&name);
            write(&top.join(&file), &template(None))?;
            eprintln!("wrote {} for locket `{name}`", file.display());
            self::key(key)?;
        }
    }
    Ok(())
}

/// Returns what `locket new [name]` run at `start` does: outside a locket, starts one named
/// `name` or after `start`; in a chain, adds `name`; given `chain` in a single locket, makes it a
/// chain.
///
/// # Errors
///
/// `chain` outside a single locket, a name missing in a chain, a single locket given any other
/// name, and a directory whose name is no locket's.
fn decide(start: &Path, name: Option<Name>) -> Result<New> {
    let chain = name.as_ref().is_some_and(|name| name.as_str() == CHAIN);
    match settings::nearest(start) {
        Some(top) if top.join(LOCKET).is_file() => {
            if chain {
                return Ok(New::Chain(top));
            }
            bail!(deploy::render::Help::new(
                format!("`{}` holds a single locket", top.display()),
                format!("make it a chain first with `locket new {CHAIN}`")
            ))
        }
        Some(top) => match name {
            _ if chain => bail!("`{}` is a chain already", top.display()),
            Some(name) => Ok(New::Chained(top, name)),
            None => bail!(
                "missing name of the new locket in chain `{}`",
                top.display()
            ),
        },
        None if chain => bail!(deploy::render::Help::new(
            "no locket here to make a chain of",
            "start one with `locket new`"
        )),
        None => {
            let name = match name {
                Some(name) => name,
                None => {
                    let directory = start.file_name().unwrap_or_default().to_string_lossy();
                    directory
                        .parse()
                        .with_context(|| format!("invalid locket name `{directory}`"))?
                }
            };
            Ok(New::Single(start.to_owned(), name))
        }
    }
}

/// Moves `top`'s `locket.toml` and its lock into `chain/`, named for the locket, and returns the
/// file's paths before and after, relative to `top`.
fn chain(top: &Path) -> Result<(PathBuf, PathBuf)> {
    let file = top.join(LOCKET);
    let (name, _) = declaration::lockets(top)
        .with_context(|| format!("failed to read `{}`", file.display()))?
        .pop_first()
        .expect("a directory holding locket.toml holds one locket");
    let dir = top.join(CHAIN);
    fs_err::create_dir(&dir)?;
    let moved = declaration::chained(&name);
    fs_err::rename(&file, top.join(&moved))?;
    let lock = declaration::lock(&file);
    if lock.exists() {
        fs_err::rename(&lock, declaration::lock(&top.join(&moved)))?;
    }
    Ok((PathBuf::from(LOCKET), moved))
}

/// Writes `contents` to a new file at `path`, refusing one already there.
fn write(path: &Path, contents: &str) -> Result<()> {
    identity::file::create_new(path, 0o644, |file| file.write_all(contents.as_bytes()))
        .with_context(|| format!("failed to write `{}`", path.display()))
}

/// Creates the key at `path`, and the directories above it, when there is none; leaves one
/// already there as it is.
fn key(path: &Path) -> Result<Option<Seed<Root>>> {
    if path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?
    {
        return Ok(None);
    }
    let key = Seed::<Root>::create_new(path)
        .with_context(|| format!("failed to create the key at `{}`", path.display()))?;
    eprintln!("created the key at {}", path.display());
    deploy::render::advise(
        "back it up with `locket key export`, every locket's keys derive from it",
    );
    Ok(Some(key))
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::settings::tests::locket;

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    // `locket new` outside a locket writes `locket.toml`, named after the directory or as
    // given, and creates the key; a key already there is left as it is.
    #[test]
    fn new_starts_a_locket_and_creates_the_key_once() {
        let home = tempfile::tempdir().expect("a directory");
        let key = home.path().join("config/locket/key");
        let top = home.path().join("home");
        fs_err::create_dir(&top).expect("a directory");
        create(&top, None, &key).expect("a new locket");
        let written = fs_err::read_to_string(top.join(LOCKET)).expect("locket.toml");
        assert_eq!(written, template(Some(&name("home"))));
        let created = fs_err::read(&key).expect("the key");

        let other = home.path().join("other");
        fs_err::create_dir(&other).expect("a directory");
        create(&other, Some(name("work")), &key).expect("another locket");
        let written = fs_err::read_to_string(other.join(LOCKET)).expect("locket.toml");
        assert_eq!(written, template(Some(&name("work"))));
        assert_eq!(fs_err::read(&key).expect("the key"), created);

        create(&top, Some(name("work")), &key).expect_err("in a locket");
        assert_eq!(fs_err::read(&key).expect("the key"), created);
    }

    // `locket new chain` moves a single locket's file and lock into `chain/` under its name; in
    // the chain, `locket new <NAME>` adds a locket named by its file, and a name is required.
    #[test]
    fn new_chain_moves_the_locket_and_new_name_adds_one() {
        let home = tempfile::tempdir().expect("a directory");
        let key = home.path().join("key");
        let top = home.path();
        fs_err::write(top.join(LOCKET), locket(Some("home"), "a")).expect("locket.toml");
        fs_err::write(top.join("locket.lock"), "{}").expect("its lock");
        create(top, Some(name(CHAIN)), &key).expect("a chain");
        assert!(!top.join(LOCKET).exists());
        assert!(top.join("chain/home.toml").is_file());
        assert_eq!(
            fs_err::read_to_string(top.join("chain/home.lock")).expect("the lock"),
            "{}"
        );
        assert!(!key.exists());

        create(&top.join(CHAIN), Some(name("work")), &key).expect("a second locket");
        let written = fs_err::read_to_string(top.join("chain/work.toml")).expect("its file");
        assert_eq!(written, template(None));
        assert!(key.is_file());
        let lockets = declaration::lockets(top).expect("the lockets");
        assert_eq!(
            lockets.keys().map(Name::as_str).collect::<Vec<_>>(),
            ["home", "work"]
        );

        assert!(create(top, Some(name("work")), &key).is_err());
        assert!(create(top, None, &key).is_err());
        create(top, Some(name(CHAIN)), &key).expect_err("a chain already");
    }

    // `chain` names no locket: as a new locket's name it means the chain, a directory named
    // `chain` is a chain's, and a file naming its locket `chain` is refused.
    #[test]
    fn chain_is_a_reserved_name() {
        let home = tempfile::tempdir().expect("a directory");
        let key = home.path().join("key");
        create(home.path(), Some(name(CHAIN)), &key).expect_err("no locket here");
        let named = home.path().join(CHAIN);
        fs_err::create_dir(&named).expect("a directory");
        create(&named, None, &key).expect_err("a chain's directory");
        assert!(!key.exists());

        let top = home.path().join("files");
        fs_err::create_dir(&top).expect("a directory");
        fs_err::write(top.join(LOCKET), locket(Some(CHAIN), "a")).expect("locket.toml");
        let refused = declaration::lockets(&top).expect_err("reserved");
        assert!(
            matches!(refused, declaration::Error::Reserved { .. }),
            "{refused:?}"
        );
    }

    // A new locket's file names the locket where `locket.toml` must, and shows commented the
    // state version, the store hosts and a host.
    #[test]
    fn template_renders() {
        expect![[r#"
            [locket]
            name    = "home"
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            # The release each class's first host is installed with; `deploy` tells it.
            # state-version = { nixos = "26.11" }
            # The hosts that hold the log and the blob store; the first leads the log.
            # store   = ["server"]
            #
            # [hosts.server]
            # system  = "x86_64-linux"
            # modules = ["base"]
            # users   = ["alice"]
        "#]]
        .assert_eq(&template(Some(&name("home"))));
    }

    // What `locket new` refuses, as the terminal shows it.
    #[test]
    fn refusals_render() {
        let home = tempfile::tempdir().expect("a directory");
        let key = home.path().join("key");
        let at = |path: &Path| path.display().to_string();
        let mut rendered = String::new();
        let mut note = |case: &str, error: anyhow::Error, path: &Path| {
            let shown = deploy::render::rendered(&error).replace(&at(path), "<dir>");
            rendered.push_str(&format!("{case}\n{shown}\n"));
        };
        note(
            "no locket to make a chain of",
            create(home.path(), Some(name(CHAIN)), &key).expect_err("no locket"),
            home.path(),
        );
        let single = home.path().join("single");
        fs_err::create_dir(&single).expect("a directory");
        create(&single, None, &key).expect("a locket");
        note(
            "a locket where one is started",
            create(&single, Some(name("work")), &key).expect_err("in a locket"),
            &single,
        );
        let chain = home.path().join("chained");
        fs_err::create_dir(&chain).expect("a directory");
        fs_err::write(chain.join(LOCKET), locket(Some("home"), "a")).expect("locket.toml");
        create(&chain, Some(name(CHAIN)), &key).expect("a chain");
        note(
            "a chain made twice",
            create(&chain, Some(name(CHAIN)), &key).expect_err("a chain already"),
            &chain,
        );
        note(
            "a locket without its name in a chain",
            create(&chain.join(CHAIN), None, &key).expect_err("no name"),
            &chain,
        );
        expect![[r#"
            no locket to make a chain of
            no locket here to make a chain of
            help: start one with `locket new`
            a locket where one is started
            `<dir>` holds a single locket
            help: make it a chain first with `locket new chain`
            a chain made twice
            `<dir>` is a chain already
            a locket without its name in a chain
            missing name of the new locket in chain `<dir>`
        "#]]
        .assert_eq(&rendered);
    }
}
