//! A world's lines: what a component's `world.wit` imports and exports.
//!
//! Outside WASI, a line of a world names a package and one of its five [`Interface`]s. A [`Line`]
//! names the package by its name and major version, `verify:prover@1`; WIT names it with a version
//! `<major>.0.0`, `verify:prover@1.0.0`. [`package`] and [`wit_package`] map one to the other, and
//! [`Line::name`] and [`Line::from_name`] a line to the name of its interface.
//!
//! A [`World`] is every line of a `world.wit`: its lines of packages, the interfaces of WASI it
//! names, and the interfaces the kernel serves natively. With the feature `parse`,
//! [`World::parse`] reads one.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

/// Why a name, or a world, is not one a component states.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Error(String);

/// One of the five interfaces of a package.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub enum Interface {
    /// Sends the package's requests.
    Client,
    /// Publishes the topic.
    Producer,
    /// Reads and watches the topic.
    Reader,
    /// Takes each event of the topic.
    Consumer,
    /// Handles the package's requests.
    Handler,
}

impl Interface {
    /// Returns the interface's name in a world.
    pub const fn as_str(self) -> &'static str {
        match self {
            Interface::Client => "client",
            Interface::Producer => "producer",
            Interface::Reader => "reader",
            Interface::Consumer => "consumer",
            Interface::Handler => "handler",
        }
    }

    /// Returns whether a world exports the interface. A world imports the others.
    pub const fn is_export(self) -> bool {
        matches!(self, Interface::Handler)
    }
}

impl fmt::Display for Interface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Interface {
    type Err = Error;

    /// Parses the interface's name in a world: `client`.
    fn from_str(s: &str) -> Result<Interface, Error> {
        Ok(match s {
            "client" => Interface::Client,
            "producer" => Interface::Producer,
            "reader" => Interface::Reader,
            "consumer" => Interface::Consumer,
            "handler" => Interface::Handler,
            _ => {
                return Err(Error(format!(
                    "`{s}` is not one of a package's five interfaces"
                )));
            }
        })
    }
}

/// One line of a world outside WASI: a package and one of its five interfaces.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Line {
    /// The package, by name and major version: `locket:mail@1`.
    pub package: String,
    /// The interface: an export for [`Interface::Handler`], an import for the others.
    pub interface: Interface,
}

impl Line {
    /// Returns the name of the line's interface, as a component imports or exports it:
    /// `locket:mail/client@1.0.0` for the client of `locket:mail@1`.
    pub fn name(&self) -> String {
        match self.package.split_once('@') {
            Some((name, major)) => format!("{name}/{}@{major}.0.0", self.interface),
            None => format!("{}/{}", self.package, self.interface),
        }
    }

    /// Returns the line whose interface is named `name`, as a component imports or exports it.
    ///
    /// # Errors
    ///
    /// Returns an error where `name` is not `<namespace>:<name>/<interface>@<major>.0.0`, with
    /// `<interface>` one of the five.
    ///
    /// # Examples
    ///
    /// ```
    /// use locket_world::{Interface, Line};
    ///
    /// let line = Line::from_name("locket:mail/client@1.0.0")?;
    /// assert_eq!(line, Line { package: "locket:mail@1".into(), interface: Interface::Client });
    /// assert_eq!(line.name(), "locket:mail/client@1.0.0");
    /// # Ok::<(), locket_world::Error>(())
    /// ```
    pub fn from_name(name: &str) -> Result<Line, Error> {
        let invalid = || Error(format!("`{name}` is not an interface of a package's five"));
        let (path, version) = name.split_once('@').ok_or_else(invalid)?;
        let (package, interface) = path.split_once('/').ok_or_else(invalid)?;
        let interface = interface.parse().map_err(|_| invalid())?;
        let package = self::package(&format!("{package}@{version}")).map_err(|_| invalid())?;
        Ok(Line { package, interface })
    }
}

impl fmt::Display for Line {
    /// Writes the line as a world states it: `import locket:mail/client@1.0.0`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let direction = if self.interface.is_export() {
            "export"
        } else {
            "import"
        };
        write!(f, "{direction} {}", self.name())
    }
}

/// Returns the package a WIT package name names, by its name and major version:
/// `verify:prover@1` for `verify:prover@1.0.0`.
///
/// # Errors
///
/// Returns an error where `wit` is not `<namespace>:<name>@<major>.0.0`.
pub fn package(wit: &str) -> Result<String, Error> {
    let invalid = || {
        Error(format!(
            "`{wit}` is not a package with a version `<major>.0.0`"
        ))
    };
    let (name, version) = wit.split_once('@').ok_or_else(invalid)?;
    let major = version.strip_suffix(".0.0").ok_or_else(invalid)?;
    if !is_name(name) || !is_major(major) {
        return Err(invalid());
    }
    Ok(format!("{name}@{major}"))
}

/// Returns the WIT package name of a package named by its name and major version:
/// `verify:prover@1.0.0` for `verify:prover@1`.
///
/// # Errors
///
/// Returns an error where `package` is not `<namespace>:<name>@<major>`.
pub fn wit_package(package: &str) -> Result<String, Error> {
    let invalid = || {
        Error(format!(
            "`{package}` is not a package with its major version"
        ))
    };
    let (name, major) = package.split_once('@').ok_or_else(invalid)?;
    if !is_name(name) || !is_major(major) {
        return Err(invalid());
    }
    Ok(format!("{name}@{major}.0.0"))
}

/// Returns whether `name` is a package's name with no version: `verify:prover`.
fn is_name(name: &str) -> bool {
    let is_id = |id: &str| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    name.split_once(':')
        .is_some_and(|(namespace, name)| is_id(namespace) && is_id(name))
}

/// Returns whether `major` is a version's major number, with no leading zero.
fn is_major(major: &str) -> bool {
    major
        .parse::<u64>()
        .is_ok_and(|number| number.to_string() == major)
}

/// An interface of WASI whose use the declaration grants or routes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub enum Wasi {
    /// `wasi:http/handler`, exported: serves the requests of the component's names.
    HttpHandler,
    /// `wasi:http/handler`, imported: sends each request to the component that serves its
    /// authority's name, as `reverse-proxy` does.
    HttpHandlerImport,
    /// `wasi:cli/run`, exported: runs once the instance starts.
    CliRun,
    /// `wasi:filesystem`, imported: reaches the paths and the state the component is granted.
    Filesystem,
    /// `wasi:sockets`, imported: listens and connects where the component is granted.
    Sockets,
    /// `wasi:http/client`, imported: sends requests to the hosts the component is granted.
    HttpClient,
    /// `wasi:config/store`, imported: reads the component's settings.
    Config,
}

impl Wasi {
    /// Returns the interface's name with no version: `wasi:http/handler`, or the package's where
    /// every interface of it counts: `wasi:filesystem`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Wasi::HttpHandler | Wasi::HttpHandlerImport => "wasi:http/handler",
            Wasi::CliRun => "wasi:cli/run",
            Wasi::Filesystem => "wasi:filesystem",
            Wasi::Sockets => "wasi:sockets",
            Wasi::HttpClient => "wasi:http/client",
            Wasi::Config => "wasi:config/store",
        }
    }

    /// Returns whether a world exports the interface. A world imports the others.
    pub const fn is_export(self) -> bool {
        matches!(self, Wasi::HttpHandler | Wasi::CliRun)
    }
}

impl fmt::Display for Wasi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A world as `world.wit` states it: what a component imports and exports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct World {
    /// Its lines of packages, in the order stated.
    pub lines: Vec<Line>,
    /// The interfaces of WASI it names that the declaration grants or routes.
    pub wasi: BTreeSet<Wasi>,
    /// Whether it imports `locket:proc/proc`, which runs the programs the component is granted.
    pub proc: bool,
    /// Whether it imports `locket:blob/store`, which adds and reads blobs.
    pub blob: bool,
}

impl World {
    /// Returns whether the world states the interface `interface` of `package`.
    pub fn states(&self, package: &str, interface: Interface) -> bool {
        self.lines.iter().any(|line| line.interface == interface && line.package == package)
    }
}

#[cfg(feature = "parse")]
impl World {
    /// Parses `world.wit`: one world, each of whose lines is an interface of another package.
    ///
    /// A world exports a package's `handler`, `wasi:http/handler` and `wasi:cli/run`. It imports
    /// a package's other four interfaces, `locket:proc/proc`, `locket:blob/store`, and the
    /// interfaces of WASI the `wasip3` crate and `wasi:config/store` provide. A package's version
    /// is `<major>.0.0`.
    ///
    /// # Errors
    ///
    /// Returns an error where `source` is not WIT, or states a world otherwise.
    pub fn parse(source: &str) -> Result<World, Error> {
        use std::collections::HashMap;

        use wit_parser::{AstItem, UnresolvedPackageGroup, WorldKey};

        let group = UnresolvedPackageGroup::parse("world.wit", source)
            .map_err(|(map, error)| Error(error.render(&map)))?;
        let package = group.main;
        let mut interfaces = HashMap::new();
        for (dependency, items) in &package.foreign_deps {
            for (interface, (item, _)) in items {
                if let AstItem::Interface(id) = item {
                    interfaces.insert(*id, (dependency, interface.as_str()));
                }
            }
        }
        let mut worlds = package.worlds.iter();
        let (Some((_, world)), None) = (worlds.next(), worlds.next()) else {
            return Err(Error("`world.wit` states other than one world".into()));
        };
        if !world.includes.is_empty() {
            return Err(Error("a world's `include` is not read".into()));
        }
        let mut parsed = World::default();
        for (export, items) in [(false, &world.imports), (true, &world.exports)] {
            for key in items.keys() {
                let id = match key {
                    WorldKey::Interface(id) => id,
                    WorldKey::Name(name) => {
                        return Err(Error(format!("`{name}` is not an interface of a package")));
                    }
                };
                let (dependency, interface) = interfaces.get(id).ok_or_else(|| {
                    Error("an interface of the world's own package is not read".into())
                })?;
                parsed.add(export, dependency, interface)?;
            }
        }
        Ok(parsed)
    }

    /// Adds the interface `interface` of `package`, exported or imported.
    fn add(
        &mut self,
        export: bool,
        package: &wit_parser::PackageName,
        interface: &str,
    ) -> Result<(), Error> {
        let name = format!("{}:{}", package.namespace, package.name);
        let line = || {
            let direction = if export { "export" } else { "import" };
            match &package.version {
                Some(version) => format!("{direction} {name}/{interface}@{version}"),
                None => format!("{direction} {name}/{interface}"),
            }
        };
        if package.namespace == "wasi" {
            let wasi = match (export, name.as_str(), interface) {
                (true, "wasi:http", "handler") => Some(Wasi::HttpHandler),
                (true, "wasi:cli", "run") => Some(Wasi::CliRun),
                (false, "wasi:filesystem", _) => Some(Wasi::Filesystem),
                (false, "wasi:sockets", _) => Some(Wasi::Sockets),
                (false, "wasi:http", "client") => Some(Wasi::HttpClient),
                (false, "wasi:http", "handler") => Some(Wasi::HttpHandlerImport),
                (false, "wasi:config", "store") => Some(Wasi::Config),
                (false, "wasi:http", "types") | (false, "wasi:clocks" | "wasi:random", _) => None,
                (false, "wasi:cli", interface) if interface != "run" => None,
                _ => {
                    return Err(Error(format!(
                        "`{}` is no interface of WASI a component has",
                        line()
                    )));
                }
            };
            self.wasi.extend(wasi);
            return Ok(());
        }
        match (export, name.as_str(), interface) {
            (false, "locket:proc", "proc") => {
                self.proc = true;
                return Ok(());
            }
            (false, "locket:blob", "store") => {
                self.blob = true;
                return Ok(());
            }
            (_, "locket:plug" | "locket:proc" | "locket:blob", _) => {
                return Err(Error(format!(
                    "`{}` is no interface a component has",
                    line()
                )));
            }
            _ => {}
        }
        let interface: Interface = interface
            .parse()
            .map_err(|error| Error(format!("`{}`: {error}", line())))?;
        if interface.is_export() != export {
            return Err(Error(format!(
                "`{}`: a world exports `handler`, and imports `client`, `producer`, `reader` and \
                 `consumer`",
                line()
            )));
        }
        let major = package
            .version
            .as_ref()
            .filter(|version| {
                version.minor == 0
                    && version.patch == 0
                    && version.pre.is_empty()
                    && version.build.is_empty()
            })
            .map(|version| version.major)
            .ok_or_else(|| {
                Error(format!(
                    "`{}`: a package's version is `<major>.0.0`",
                    line()
                ))
            })?;
        self.lines.push(Line {
            package: format!("{name}@{major}"),
            interface,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A package is named by its major version in a line, and by `<major>.0.0` in WIT.
    #[test]
    fn a_package_maps_between_its_major_version_and_wit() {
        assert_eq!(package("verify:prover@1.0.0").unwrap(), "verify:prover@1");
        assert_eq!(
            wit_package("verify:prover@1").unwrap(),
            "verify:prover@1.0.0"
        );
        assert_eq!(
            package("google-cloud:machine@12.0.0").unwrap(),
            "google-cloud:machine@12"
        );
        for wit in [
            "verify:prover@1.1.0",
            "verify:prover@1.0.0-rc",
            "verify:prover",
            "prover@1.0.0",
        ] {
            assert!(package(wit).is_err(), "{wit}");
        }
        for package in [
            "verify:prover@01",
            "verify:prover@1.0.0",
            "verify:prover",
            "Verify:prover@1",
        ] {
            assert!(wit_package(package).is_err(), "{package}");
        }
    }

    // A line is the name of its interface, and back.
    #[test]
    fn a_line_maps_to_the_name_of_its_interface() {
        let line = Line {
            package: "acme:proofs@2".into(),
            interface: Interface::Producer,
        };
        assert_eq!(line.name(), "acme:proofs/producer@2.0.0");
        assert_eq!(line.to_string(), "import acme:proofs/producer@2.0.0");
        assert_eq!(Line::from_name(&line.name()).unwrap(), line);
        for name in [
            "wasi:http/handler@0.3.0",
            "locket:proc/proc@1.0.0",
            "locket:blob/client",
            "locket:blob/client@1.2.0",
        ] {
            assert!(Line::from_name(name).is_err(), "{name}");
        }
    }

    #[cfg(feature = "parse")]
    mod parse {
        use super::*;

        // A world's lines are read without the packages they name, beside its interfaces of WASI.
        #[test]
        fn reads_lines_and_wasi() {
            let world = World::parse(
                "package component:prover;\n\
                 world prover {\n\
                     import verify:proofs/producer@1.0.0;\n\
                     import locket:mail/client@1.0.0;\n\
                     import locket:proc/proc@1.0.0;\n\
                     import locket:blob/store@1.0.0;\n\
                     import wasi:filesystem/preopens@0.3.0;\n\
                     import wasi:clocks/monotonic-clock@0.3.0;\n\
                     import wasi:config/store@0.2.0-rc.1;\n\
                     export verify:prover/handler@1.0.0;\n\
                     export wasi:cli/run@0.3.0;\n\
                 }\n",
            )
            .unwrap();
            let lines: Vec<String> = world.lines.iter().map(Line::to_string).collect();
            assert_eq!(
                lines,
                [
                    "import verify:proofs/producer@1.0.0",
                    "import locket:mail/client@1.0.0",
                    "export verify:prover/handler@1.0.0",
                ]
            );
            assert_eq!(
                world.wasi,
                BTreeSet::from([Wasi::CliRun, Wasi::Filesystem, Wasi::Config])
            );
            assert!(world.proc);
            assert!(world.blob);
        }

        // A line a component cannot have is refused, naming it.
        #[test]
        fn refuses_what_a_component_cannot_have() {
            for (line, message) in [
                (
                    "import verify:prover/handler@1.0.0",
                    "a world exports `handler`",
                ),
                (
                    "export verify:prover/client@1.0.0",
                    "a world exports `handler`",
                ),
                ("import verify:prover/other@1.0.0", "`other` is not one of"),
                ("import verify:prover/client@1.1.0", "`<major>.0.0`"),
                ("export wasi:cli/environment@0.3.0", "no interface of WASI"),
                ("import wasi:keyvalue/store@0.2.0", "no interface of WASI"),
                (
                    "import locket:plug/types@1.0.0",
                    "no interface a component has",
                ),
                (
                    "import locket:blob/client@1.0.0",
                    "no interface a component has",
                ),
            ] {
                let source = format!("package component:x;\nworld x {{\n    {line};\n}}\n");
                let error = World::parse(&source).unwrap_err().to_string();
                assert!(
                    error.contains(line) && error.contains(message),
                    "{line}: {error}"
                );
            }
        }
    }

    // Each type's structural hash: a change of shape shows as a diff here.
    #[test]
    fn schemas() {
        fn hash<T: Schema>() -> String {
            let key = postcard_schema::key::Key::for_path::<T>("").to_bytes();
            key.iter().map(|byte| format!("{byte:02x}")).collect()
        }
        let hashes = [
            ("Interface", hash::<Interface>()),
            ("Line", hash::<Line>()),
            ("Wasi", hash::<Wasi>()),
            ("World", hash::<World>()),
        ];
        let hashes: String =
            hashes.iter().map(|(name, hash)| format!("{name} {hash}\n")).collect();
        expect_test::expect![[r#"
            Interface d5289c5e3a16140f
            Line 9680552c4c0e515d
            Wasi 6d40acb85767de87
            World 4d5137a6982f3bd8
        "#]].assert_eq(&hashes);
    }
}
