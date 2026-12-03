//! [`Settings`]: where every command finds its locket and the key. The locket is found from
//! `-C` or the current directory as git finds its root: the nearest directory holding
//! `locket.toml` or `chain/`. A command that takes a locket's name uses it; otherwise the only
//! locket, or the one chosen at a terminal. The key is `LOCKET_KEY`, by default `locket/key`
//! below the user's configuration directory; what locket writes to keep, as an image, is below
//! `locket/` of the user's cache directory, each by the XDG Base Directory specification.
//!
//! A command that reads the locket's files opens it ([`Settings::declaration`]). A command that
//! reaches the locket's hosts reads its name and pinned identity alone ([`Settings::source`]):
//! from the locket's files when it runs among them, else from this machine's membership, which
//! each host's system installs at [`MEMBERSHIP`].

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context as _, Result, anyhow, bail};
use declaration::{CHAIN, LOCKET, Locket, MEMBERSHIP, Membership};
use deploy::reach::{self, Reach};
use identity::{Id, Name, Root, Seed};

use crate::terminal;

/// The variable that names the key's path.
const KEY_VARIABLE: &str = "LOCKET_KEY";

/// The key's path below the user's configuration directory.
const KEY: &str = "locket/key";

/// locket's directory below the user's cache directory.
const CACHE: &str = "locket";

/// Where `locket` runs: the directory it finds its locket from.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub(crate) struct Settings {
    /// Run in DIR
    #[arg(short = 'C', global = true, value_name = "DIR")]
    pub(crate) directory: Option<PathBuf>,
}

impl Settings {
    /// Returns the top of the locket's directory: the nearest of `-C`'s directory, else the
    /// current directory, and its ancestors that holds `locket.toml` or `chain/`.
    ///
    /// # Errors
    ///
    /// The current directory failing to read, and no such directory.
    pub(crate) fn top(&self) -> Result<PathBuf> {
        let start = self.start(Path::new("."))?;
        nearest(&start).ok_or_else(outside)
    }

    /// Returns the absolute directory the locket is found from: `-C`'s, else `current`.
    pub(crate) fn start(&self, current: &Path) -> Result<PathBuf> {
        let directory = self.directory.as_deref().unwrap_or(current);
        std::path::absolute(directory)
            .with_context(|| format!("failed to resolve `{}`", directory.display()))
    }

    /// Returns where a reaching command finds locket `name`, or the only one: the locket's
    /// files, when it runs among them or `-C` names them; else this machine's membership at
    /// [`MEMBERSHIP`], which `name` may only name.
    ///
    /// # Errors
    ///
    /// `-C` naming no locket, neither a locket nor a membership, `name` naming another locket
    /// than this machine's, and each error of [`Settings::locket`] and [`Membership::read`].
    pub(crate) fn source(&self, name: Option<&Name>) -> Result<Source> {
        self.source_from(Path::new("."), Path::new(MEMBERSHIP), name)
    }

    /// Returns the [`Source`] of [`Settings::source`], for the current directory `current` and
    /// the membership at `membership`.
    fn source_from(
        &self,
        current: &Path,
        membership: &Path,
        name: Option<&Name>,
    ) -> Result<Source> {
        let start = self.start(current)?;
        if let Some(top) = nearest(&start) {
            let (name, file) = self.locket(&top, name)?;
            return Ok(Source::Files { top, name, file });
        }
        if self.directory.is_some() {
            return Err(outside());
        }
        let membership = Membership::read(membership)?
            .with_context(|| format!("{OUTSIDE}, and this machine belongs to no locket"))?;
        if let Some(name) = name
            && name != membership.name()
        {
            bail!(
                "unknown locket `{name}`: this machine belongs to `{}`",
                membership.name()
            );
        }
        Ok(Source::Membership(membership))
    }

    /// Returns the name and file of locket `name` in the directory `top`, or, unnamed, of its
    /// only locket or the one chosen at a terminal among several; `None` when it holds none.
    ///
    /// # Errors
    ///
    /// `name` naming no locket, the lockets failing to read, and several lockets with none
    /// named or chosen.
    pub(crate) fn declared(
        &self,
        top: &Path,
        name: Option<&Name>,
    ) -> Result<Option<(Name, PathBuf)>> {
        let mut lockets = lockets(top)?;
        if let Some(name) = name {
            return match lockets.remove_entry(name) {
                Some(locket) => Ok(Some(locket)),
                None => bail!("unknown locket `{name}` in `{}`", top.display()),
            };
        }
        let chosen = match lockets.len() {
            0 => return Ok(None),
            1 => lockets.keys().next().cloned(),
            _ => Some(choose(&lockets.keys().cloned().collect::<Vec<_>>())?),
        };
        Ok(chosen.and_then(|chosen| lockets.remove_entry(&chosen)))
    }

    /// Returns the name and file of locket `name`, as [`Settings::declared`] finds them.
    ///
    /// # Errors
    ///
    /// No locket in `chain/`, as well as each error of [`Settings::declared`].
    pub(crate) fn locket(&self, top: &Path, name: Option<&Name>) -> Result<(Name, PathBuf)> {
        self.declared(top, name)?.ok_or_else(|| {
            anyhow!(deploy::shell::Help::new(
                format!("no locket in `{CHAIN}/`"),
                "add one with `locket new <NAME>`"
            ))
        })
    }

    /// Returns the name and file of the locket that declares `host`: the one `host` names, or
    /// else the only one of the chain that declares it.
    ///
    /// # Errors
    ///
    /// No locket, or several, declaring the host, and each error of [`Settings::locket`].
    pub(crate) fn locket_of(&self, top: &Path, host: &HostRef) -> Result<(Name, PathBuf)> {
        if host.locket.is_some() {
            return self.locket(top, host.locket.as_ref());
        }
        let lockets = lockets(top)?;
        if lockets.len() < 2 {
            return self.locket(top, None);
        }
        let mut declaring = Vec::new();
        for (name, file) in lockets {
            let hosts = declaration::hosts(&file)
                .with_context(|| format!("failed to read `{}`", file.display()))?;
            if hosts.contains_key(&host.host) {
                declaring.push((name, file));
            }
        }
        match <[_; 1]>::try_from(declaring) {
            Ok([locket]) => Ok(locket),
            Err(declaring) if declaring.is_empty() => {
                bail!("unknown host `{}` in `{CHAIN}/`", host.host)
            }
            Err(declaring) => {
                let names: Vec<String> = declaring
                    .iter()
                    .map(|(name, _)| format!("`{name}`"))
                    .collect();
                bail!(deploy::shell::Help::new(
                    format!("host `{}` is in lockets {}", host.host, names.join(", ")),
                    format!("name one as `<LOCKET>/{}`", host.host)
                ))
            }
        }
    }

    /// Finds the only locket, or the one chosen, as [`Settings::source`] does, then reads the
    /// key and binds as [`Reach::new`] binds, admitting no host.
    pub(crate) async fn reach(&self) -> Result<Reach> {
        self.source(None)?.reach(&root()?).await
    }

    /// Binds as [`Settings::reach`] does, for the locket `host` names, admitting `host`, and
    /// returns the reach with the host's id.
    pub(crate) async fn admitting(&self, host: &HostRef) -> Result<(Reach, Id<identity::Host>)> {
        let root = root()?;
        let membership = self.source(host.locket.as_ref())?.membership(&root)?;
        let id = root.child(membership.name()).child(&host.host).id();
        let endpoint = reach::endpoint(&membership);
        Ok((Reach::new(&membership, &root, [id], endpoint).await?, id))
    }

    /// Returns the top of the locket's directory and locket `name`'s declaration under `root`.
    pub(crate) fn declaration(
        &self,
        root: &Seed<Root>,
        name: Option<&Name>,
    ) -> Result<(PathBuf, Locket)> {
        let top = self.top()?;
        let (_, file) = self.locket(&top, name)?;
        Ok((top, open(&file, root)?))
    }
}

/// A host as a command names it: `HOST`, or `LOCKET/HOST` where the chain holds several lockets
/// that declare it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostRef {
    /// The locket, when named.
    pub(crate) locket: Option<Name>,
    /// The host.
    pub(crate) host: Name,
}

impl FromStr for HostRef {
    type Err = anyhow::Error;

    /// Parses `HOST` or `LOCKET/HOST`.
    fn from_str(text: &str) -> Result<Self> {
        let (locket, host) = match text.split_once('/') {
            Some((locket, host)) => (Some(locket.parse()?), host),
            None => (None, text),
        };
        Ok(HostRef {
            locket,
            host: host.parse()?,
        })
    }
}

impl fmt::Display for HostRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.locket {
            Some(locket) => write!(f, "{locket}/{}", self.host),
            None => write!(f, "{}", self.host),
        }
    }
}

/// Where a reaching command finds its locket, as [`Settings::source`] returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    /// The top of the locket's directory, and the locket's name and file.
    Files {
        top: PathBuf,
        name: Name,
        file: PathBuf,
    },
    /// This machine's membership.
    Membership(Membership),
}

impl Source {
    /// Returns the locket's name and identity: derived under `root` from the locket's file, or
    /// this machine's membership.
    ///
    /// # Errors
    ///
    /// The locket's file failing to read or to parse.
    pub(crate) fn membership(&self, root: &Seed<Root>) -> Result<Membership> {
        match self {
            Source::Files { file, .. } => Membership::open(file, root)
                .with_context(|| format!("failed to read `{}`", file.display())),
            Source::Membership(membership) => Ok(membership.clone()),
        }
    }
}

impl Source {
    /// Returns the hosts of the locket's file, or `None` from a membership.
    ///
    /// # Errors
    ///
    /// The locket's file failing to read.
    pub(crate) fn hosts(&self) -> Result<Option<BTreeMap<Name, declaration::Declared>>> {
        match self {
            Source::Files { file, .. } => declaration::hosts(file)
                .with_context(|| format!("failed to read `{}`", file.display()))
                .map(Some),
            Source::Membership(_) => Ok(None),
        }
    }

    /// Binds as [`Reach::new`] does, for the locket at this source under the key `root`,
    /// admitting no host.
    ///
    /// # Errors
    ///
    /// The membership failing to read, and what [`Reach::new`] returns.
    pub(crate) async fn reach(&self, root: &Seed<Root>) -> Result<Reach> {
        let membership = self.membership(root)?;
        let endpoint = reach::endpoint(&membership);
        Reach::new(&membership, root, [], endpoint).await
    }
}

/// Returns the lockets of the directory `top`, by name.
fn lockets(top: &Path) -> Result<BTreeMap<Name, PathBuf>> {
    declaration::lockets(top)
        .with_context(|| format!("failed to read the lockets of `{}`", top.display()))
}

/// Returns the nearest of `start` and its ancestors that holds `locket.toml` or `chain/`.
pub(crate) fn nearest(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(LOCKET).is_file() || dir.join(CHAIN).is_dir())
        .map(Path::to_owned)
}

/// What a directory no locket holds is.
const OUTSIDE: &str = "not in a locket: no locket.toml or chain/ here or above";

/// Returns the refusal of a directory no locket holds.
fn outside() -> anyhow::Error {
    anyhow!(deploy::shell::Help::new(OUTSIDE, "run `locket new`"))
}

/// Returns the key's path: `LOCKET_KEY`, else [`KEY`] below the user's configuration directory.
pub(crate) fn key() -> Result<PathBuf> {
    key_path(
        std::env::var_os(KEY_VARIABLE),
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::home_dir(),
    )
    .ok_or_else(|| {
        anyhow!(deploy::shell::Help::new(
            "no home directory for the key",
            format!("set `{KEY_VARIABLE}`")
        ))
    })
}

/// Returns locket's cache directory: [`CACHE`] below the user's cache directory.
pub(crate) fn cache() -> Result<PathBuf> {
    base(
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::home_dir(),
        ".cache",
    )
    .map(|directory| directory.join(CACHE))
    .ok_or_else(|| anyhow!("cache directory not found: no home directory"))
}

/// Reads the key. A key missing at its path is refused with the command that creates one: only
/// `locket new` writes a key.
pub(crate) fn root() -> Result<Seed<Root>> {
    read(&key()?)
}

/// Opens the locket in `file` under `root`.
pub(crate) fn open(file: &Path, root: &Seed<Root>) -> Result<Locket> {
    Locket::open(file, root)
        .with_context(|| format!("failed to read the locket in `{}`", file.display()))
}

/// Reads the key at `path`, refusing a missing one with the command that creates it.
pub(crate) fn read(path: &Path) -> Result<Seed<Root>> {
    Seed::<Root>::read(path).map_err(|error| match error {
        identity::Error::Io(error) if error.kind() == io::ErrorKind::NotFound => {
            anyhow!(deploy::shell::Help::new(
                format!("no key at `{}`", path.display()),
                "create one with `locket new`"
            ))
        }
        error => anyhow::Error::from(error)
            .context(format!("failed to read the key at `{}`", path.display())),
    })
}

/// Returns the locket chosen at a terminal among `several`, listed by number.
///
/// # Errors
///
/// No terminal to choose at, and an answer that is neither a listed number nor a listed name.
fn choose(several: &[Name]) -> Result<Name> {
    let listed: Vec<String> = several.iter().map(|name| format!("`{name}`")).collect();
    let refused = || {
        anyhow!(deploy::shell::Help::new(
            format!("several lockets ({})", listed.join(", ")),
            "name one"
        ))
    };
    if !terminal::is_terminal() {
        return Err(refused());
    }
    for (number, locket) in several.iter().enumerate() {
        eprintln!("{:>3}  {locket}", number + 1);
    }
    let answer = terminal::line(&format!("locket [1-{}]:", several.len()))?;
    let chosen = answer
        .parse::<usize>()
        .ok()
        .and_then(|number| several.get(number.checked_sub(1)?))
        .or_else(|| several.iter().find(|locket| locket.as_str() == answer));
    chosen.cloned().with_context(|| {
        format!(
            "invalid answer `{answer}`: expected a number from 1 to {} or a locket's name",
            several.len()
        )
    })
}

/// Returns the key's path: `variable` when set, else [`KEY`] below the user's configuration
/// directory, `xdg_config_home` or `.config` below `home` ([`base`]).
fn key_path(
    variable: Option<std::ffi::OsString>,
    xdg_config_home: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    variable
        .map(PathBuf::from)
        .or_else(|| base(xdg_config_home, home, ".config").map(|directory| directory.join(KEY)))
}

/// Returns a base directory of the XDG Base Directory specification, which locket follows on
/// Linux and macOS alike: `variable`'s value when it is absolute, else `default` below `home`.
fn base(
    variable: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
    default: &str,
) -> Option<PathBuf> {
    variable
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .or_else(|| home.map(|home| home.join(default)))
}

#[cfg(test)]
pub(crate) mod tests {
    use expect_test::expect;

    use super::*;

    /// A locket's file declaring host `host`: `locket.toml` when it states `name`.
    pub(crate) fn locket(name: Option<&str>, host: &str) -> String {
        let name = name
            .map(|name| format!("name = \"{name}\"\n"))
            .unwrap_or_default();
        format!(
            "[locket]\n{name}nixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
             [roles]\nstore = [\"{host}\"]\n[hosts.{host}]\nsystem = \"x86_64-linux\"\n"
        )
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn at(directory: &Path) -> Settings {
        Settings {
            directory: Some(directory.to_owned()),
        }
    }

    // A single locket is `locket.toml`, named inside; a chain is `chain/<name>.toml`, each named
    // by its file; both are found from below. Outside either, the refusal says what was looked
    // for and how to start one.
    #[test]
    fn lockets_are_found_single_chained_or_not_at_all() {
        let single = tempfile::tempdir().expect("a directory");
        let top = single.path();
        fs_err::write(top.join(LOCKET), locket(Some("home"), "a")).expect("locket.toml");
        let nested = top.join("modules/shell");
        fs_err::create_dir_all(&nested).expect("a directory");
        assert_eq!(at(&nested).top().expect("found"), top);
        let found = at(&nested).locket(top, None).expect("the only locket");
        assert_eq!(found, (name("home"), top.join(LOCKET)));
        assert!(at(top).locket(top, Some(&name("work"))).is_err());

        let chain = tempfile::tempdir().expect("a directory");
        let top = chain.path();
        fs_err::create_dir_all(top.join(CHAIN)).expect("chain/");
        assert_eq!(at(top).top().expect("found"), top);
        at(top).locket(top, None).expect_err("none");
        fs_err::write(top.join("chain/home.toml"), locket(None, "a")).expect("a locket");
        fs_err::write(top.join("chain/home.lock"), "{}").expect("its lock");
        let found = at(top).locket(top, None).expect("the only locket");
        assert_eq!(found, (name("home"), top.join("chain/home.toml")));
        fs_err::write(top.join("chain/work.toml"), locket(None, "b")).expect("a locket");
        if !terminal::is_terminal() {
            at(top).locket(top, None).expect_err("two");
        }
        let found = at(top)
            .locket(top, Some(&name("work")))
            .expect("a named locket");
        assert_eq!(found, (name("work"), top.join("chain/work.toml")));

        let outside = tempfile::tempdir().expect("a directory");
        at(outside.path()).top().expect_err("outside");
    }

    // A host is found in the one locket of the chain that declares it; a host several declare
    // is named with its locket.
    #[test]
    fn a_host_is_found_in_the_locket_that_declares_it() {
        let chain = tempfile::tempdir().expect("a directory");
        let top = chain.path();
        fs_err::create_dir_all(top.join(CHAIN)).expect("chain/");
        fs_err::write(top.join("chain/home.toml"), locket(None, "a")).expect("a locket");
        fs_err::write(top.join("chain/work.toml"), locket(None, "b")).expect("a locket");
        fs_err::write(top.join("chain/test.toml"), locket(None, "b")).expect("a locket");
        let host = |text: &str| text.parse::<HostRef>().expect("a host");
        let settings = at(top);
        assert_eq!(
            settings.locket_of(top, &host("a")).expect("one").0,
            name("home")
        );
        settings.locket_of(top, &host("b")).expect_err("two");
        assert_eq!(
            settings.locket_of(top, &host("work/b")).expect("named").0,
            name("work")
        );
        settings.locket_of(top, &host("c")).expect_err("none");
        assert_eq!(host("work/b").to_string(), "work/b");
        assert!("work/".parse::<HostRef>().is_err());
        assert!("/b".parse::<HostRef>().is_err());
    }

    /// A membership of the locket `dev`.
    const MEMBERSHIP_OF_DEV: &str = r#"name = "dev"

[locket]
id = "208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b"
log = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716"
"#;

    // A reaching command finds its locket among its files, even on a machine that belongs to a
    // locket; outside them, by the machine's membership, which a locket's name may only name;
    // with neither, the refusal says both. `-C` names a locket's directory.
    #[test]
    fn reaching_commands_find_the_files_then_the_membership() {
        let files = tempfile::tempdir().expect("a directory");
        let top = files.path();
        let file = top.join(LOCKET);
        fs_err::write(&file, locket(Some("dev"), "a")).expect("locket.toml");
        fs_err::create_dir_all(top.join("modules")).expect("a directory");
        let machine = tempfile::tempdir().expect("a directory");
        let membership = machine.path().join("membership.toml");
        fs_err::write(&membership, MEMBERSHIP_OF_DEV).expect("a membership");
        let none = machine.path().join("none.toml");
        let outside = tempfile::tempdir().expect("a directory");
        let here = Settings { directory: None };

        let found = here
            .source_from(&top.join("modules"), &membership, None)
            .expect("the files");
        assert_eq!(
            found,
            Source::Files {
                top: top.to_owned(),
                name: name("dev"),
                file: file.clone(),
            }
        );
        let root = Seed::<Root>::generate();
        let derived = found.membership(&root).expect("the derived membership");
        assert_eq!(derived.name(), &name("dev"));
        assert_eq!(derived.locket().log(), root.child(&name("dev")).log().id());

        let found = here
            .source_from(outside.path(), &membership, None)
            .expect("the membership");
        let read = Membership::read(&membership).expect("a membership");
        assert_eq!(found, Source::Membership(read.clone().expect("a file")));
        assert_eq!(
            found.membership(&root).expect("the membership"),
            read.expect("a file")
        );
        assert!(matches!(
            here.source_from(outside.path(), &membership, Some(&name("dev"))),
            Ok(Source::Membership(_))
        ));
        here.source_from(outside.path(), &membership, Some(&name("prod")))
            .expect_err("another locket");
        here.source_from(outside.path(), &none, None)
            .expect_err("neither");
        at(outside.path())
            .source_from(top, &membership, None)
            .expect_err("-C outside");
    }

    // The key is `LOCKET_KEY`, else `locket/key` below the configuration directory:
    // `XDG_CONFIG_HOME` when it is absolute, else `~/.config`, on either platform; the cache
    // directory likewise `XDG_CACHE_HOME`, else `~/.cache`.
    #[test]
    fn key_is_named_by_its_variable_or_below_the_configuration_directory() {
        let home = || Some(PathBuf::from("/home/dyl"));
        assert_eq!(
            key_path(Some("/k".into()), Some("/xdg".into()), home()),
            Some(PathBuf::from("/k"))
        );
        assert_eq!(
            key_path(None, None, home()),
            Some(PathBuf::from("/home/dyl/.config/locket/key"))
        );
        assert_eq!(
            key_path(None, Some("/xdg".into()), home()),
            Some(PathBuf::from("/xdg/locket/key"))
        );
        assert_eq!(
            key_path(None, Some("relative".into()), home()),
            Some(PathBuf::from("/home/dyl/.config/locket/key"))
        );
        assert_eq!(key_path(None, None, None), None);
        assert_eq!(
            base(None, home(), ".cache"),
            Some(PathBuf::from("/home/dyl/.cache"))
        );
        assert_eq!(
            base(Some("/c".into()), home(), ".cache"),
            Some(PathBuf::from("/c"))
        );
    }

    // A key missing at its path is refused with the command that creates one, and nothing is
    // written there.
    #[test]
    fn missing_key_names_locket_new_and_creates_none() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("key");
        read(&path).expect_err("no key");
        assert!(!path.exists());
    }

    // What the settings refuse, as the terminal shows it.
    #[test]
    fn refusals_render() {
        let chain = tempfile::tempdir().expect("a directory");
        let top = chain.path();
        fs_err::create_dir_all(top.join(CHAIN)).expect("chain/");
        let host = |text: &str| text.parse::<HostRef>().expect("a host");
        let settings = at(top);
        let mut rendered = String::new();
        let mut note = |case: &str, error: anyhow::Error| {
            rendered.push_str(&format!("{case}\n{}\n", deploy::shell::rendered(&error)));
        };
        note("no locket", settings.locket(top, None).expect_err("none"));
        fs_err::write(top.join("chain/home.toml"), locket(None, "a")).expect("a locket");
        fs_err::write(top.join("chain/work.toml"), locket(None, "b")).expect("a locket");
        fs_err::write(top.join("chain/test.toml"), locket(None, "b")).expect("a locket");
        note(
            "a host of two lockets",
            settings.locket_of(top, &host("b")).expect_err("two"),
        );
        note(
            "an unknown host",
            settings.locket_of(top, &host("c")).expect_err("none"),
        );
        let outside = tempfile::tempdir().expect("a directory");
        note(
            "outside a locket",
            at(outside.path()).top().expect_err("outside"),
        );
        let key = outside.path().join("key");
        let shown = deploy::shell::rendered(&read(&key).expect_err("no key"));
        rendered.push_str(&format!(
            "no key\n{}\n",
            shown.replace(&key.display().to_string(), "<key>")
        ));
        expect![[r#"
            no locket
            no locket in `chain/`
            help: add one with `locket new <NAME>`
            a host of two lockets
            host `b` is in lockets `test`, `work`
            help: name one as `<LOCKET>/b`
            an unknown host
            unknown host `c` in `chain/`
            outside a locket
            not in a locket: no locket.toml or chain/ here or above
            help: run `locket new`
            no key
            no key at `<key>`
            help: create one with `locket new`
        "#]]
        .assert_eq(&rendered);
    }
}
