//! `locket new [NAME]`: a locket started here, `locket.toml`, or one added to the chain here,
//! `chain/<NAME>.toml`; and `locket new chain`, which makes the single locket here a chain by
//! moving its file and lock into `chain/`. Starting a locket creates the key when there is none,
//! and never replaces one. `locket new app <NAME>` writes an app's repository at `./<NAME>`, from
//! `crates/app/template/`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail, ensure};
use declaration::{CHAIN, LOCKET};
use identity::{Name, Root, Seed};

use crate::settings::{self, Settings};

/// What a new locket's file holds: its name in `locket.toml`, the nixpkgs its hosts build from,
/// and commented, the state version of each class of host, the roles with what each does, and
/// the shape of a host, which states its modules and users.
fn template(name: Option<&Name>) -> String {
    let name = name
        .map(|name| format!("name    = \"{name}\"\n"))
        .unwrap_or_default();
    format!(
        "[locket]\n{name}nixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
         # The release each class's first host is installed with; `deploy` tells it.\n\
         # state-version = {{ nixos = \"26.11\" }}\n\n\
         # [roles]\n\
         # store   = [\"server\"]  # keeps built systems; the first holds the log\n\
         # builder = [\"server\"]  # builds the NixOS hosts' systems\n\
         #\n# [hosts.server]\n# system  = \"x86_64-linux\"\n\
         # modules = [\"base\"]\n# users   = [\"alice\"]\n"
    )
}

/// The path of a file of the app template and its contents.
macro_rules! template_file {
    ($path:literal) => {
        (
            $path,
            include_str!(concat!("../../../crates/app/template/", $path)),
        )
    };
}

/// The files of a new app's repository, by path, with [`PLACEHOLDER`] standing for its name, and
/// with its hyphens as underscores in a Rust path.
const APP: [(&str, &str); 9] = [
    template_file!(".gitignore"),
    template_file!("Cargo.lock"),
    template_file!("Cargo.toml"),
    template_file!("flake.nix"),
    template_file!("rust-toolchain.toml"),
    template_file!("src/index.html"),
    template_file!("src/lib.rs"),
    template_file!("wit/deps/locket-app/app.wit"),
    template_file!("wit/topics.wit"),
];

/// The name of the app `crates/app/template/` is.
const PLACEHOLDER: &str = "app-template";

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
            let file = Path::new(CHAIN).join(format!("{name}.toml"));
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

/// Writes app `name`'s repository at `./<name>` and commits it with its locks: the flake's, and
/// Cargo's, which `cargo` writes in the flake's development shell.
pub(crate) fn app(settings: &Settings, name: &Name) -> Result<()> {
    let dir = write_app(&settings.start(Path::new("."))?, name)?;
    exec(&dir, "git", &["init", "--quiet"])?;
    exec(&dir, "git", &["add", "--all"])?;
    exec(
        &dir,
        "nix",
        &["develop", "--command", "cargo", "generate-lockfile"],
    )?;
    exec(&dir, "git", &["add", "--all"])?;
    let message = format!("feat: start app {name}");
    exec(&dir, "git", &["commit", "--quiet", "--message", &message])?;
    eprintln!("wrote app `{name}` at {}", dir.display());
    deploy::render::advise(&format!(
        "write `apps/{name}.nix` as `{{ source = \"<flake reference>\"; }}` and list it in a host's `apps`"
    ));
    Ok(())
}

/// Writes app `name`'s files into the new directory `<start>/<name>` and returns it.
///
/// # Errors
///
/// `name` no WIT namespace, which its package `<name>:topics` needs, `start` in a locket, and a
/// file at `<start>/<name>`.
fn write_app(start: &Path, name: &Name) -> Result<PathBuf> {
    ensure!(
        protocol::app::is_namespace(name),
        "app `{name}` is no WIT namespace, which its package `{name}:topics` needs: each word \
         between `-` starts with a letter"
    );
    if let Some(top) = settings::nearest(start) {
        bail!("`{}` is a locket's, not an app's repository", top.display());
    }
    let dir = start.join(name.as_str());
    fs_err::create_dir(&dir)?;
    for (path, contents) in APP {
        write(
            &dir.join(path),
            &contents.replace(PLACEHOLDER, name.as_str()).replace(
                &PLACEHOLDER.replace('-', "_"),
                &name.as_str().replace('-', "_"),
            ),
        )?;
    }
    Ok(dir)
}

/// Runs `program` with `args` in `dir`, its output on this process's.
fn exec(dir: &Path, program: &str, args: &[&str]) -> Result<()> {
    let line = format!("{program} {}", args.join(" "));
    let status = Command::new(program)
        .args(args)
        .current_dir(dir)
        .status()
        .with_context(|| format!("failed to run `{line}`"))?;
    ensure!(
        status.success(),
        "`{line}` failed in `{}`: {status}",
        dir.display()
    );
    Ok(())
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
    let moved = Path::new(CHAIN).join(format!("{name}.toml"));
    fs_err::rename(&file, top.join(&moved))?;
    let lock = declaration::lock(&file);
    if lock.exists() {
        fs_err::rename(&lock, declaration::lock(&top.join(&moved)))?;
    }
    Ok((PathBuf::from(LOCKET), moved))
}

/// Writes `contents` to a new file at `path`, refusing one already there.
fn write(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    let mut file = fs_err::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    std::io::Write::write_all(&mut file, contents.as_bytes())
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
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs_err::create_dir_all(parent)?;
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
        assert!(written.contains("name    = \"home\""), "{written}");
        for role in ["store", "builder"] {
            let labelled = written
                .lines()
                .any(|line| line.starts_with(&format!("# {role} ")) && line.contains("]  # "));
            assert!(labelled, "{role} in {written}");
        }
        let created = fs_err::read(&key).expect("the key");

        let other = home.path().join("other");
        fs_err::create_dir(&other).expect("a directory");
        create(&other, Some(name("work")), &key).expect("another locket");
        let written = fs_err::read_to_string(other.join(LOCKET)).expect("locket.toml");
        assert!(written.contains("name    = \"work\""), "{written}");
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
        assert!(!written.contains("name"), "{written}");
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

    // `locket new app <NAME>` writes the template under the app's name, outside a locket only,
    // and never over a file.
    #[test]
    fn new_app_writes_the_template_named() {
        let home = tempfile::tempdir().expect("a directory");
        let dir = write_app(home.path(), &name("site")).expect("an app");
        let manifest = fs_err::read_to_string(dir.join("Cargo.toml")).expect("its manifest");
        assert!(manifest.contains("name = \"site\""), "{manifest}");
        for (path, _) in APP {
            let contents = fs_err::read_to_string(dir.join(path)).expect("a file");
            assert!(!contents.contains(PLACEHOLDER), "{path}");
            assert!(!contents.contains("app_template"), "{path}");
        }
        assert!(write_app(home.path(), &name("site")).is_err());
        assert!(write_app(home.path(), &name("dev-3")).is_err());

        fs_err::write(home.path().join(LOCKET), locket(Some("home"), "a")).expect("locket.toml");
        write_app(home.path(), &name("other")).expect_err("in a locket");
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
            matches!(refused, declaration::Error::Declared { .. }),
            "{refused:?}"
        );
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
        note(
            "an app inside a locket",
            write_app(&single, &name("site")).expect_err("in a locket"),
            &single,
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
            an app inside a locket
            `<dir>` is a locket's, not an app's repository
        "#]]
        .assert_eq(&rendered);
    }
}
