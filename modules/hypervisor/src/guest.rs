//! [`Guest`]: a host's machine table of kind `hypervisor`, and [`Size`], its memory's and disk's.

use std::fmt;
use std::str::FromStr;

use identity::Name;
use nix::Platform;
use serde::Deserialize;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::Error;

/// A guest: a NixOS host in a virtual machine of the hypervisor on a Mac of the locket, as its
/// `machine = { hypervisor = { host, memory, disk } }` states it, with `nested-virtualization`
/// false unless stated.
///
/// The guest is given every core of its Mac but two. Its devices and the folders it shares with
/// its Mac are its own system's (`locket.displays`, `locket.sound`, `locket.shares`).
///
/// # Examples
///
/// ```
/// use hypervisor::{Guest, Size};
///
/// let table: toml::Table = toml::from_str(
///     r#"hypervisor = { host = "laptop", memory = "12GiB", disk = "200GiB" }"#,
/// )?;
/// let guest = Guest::try_from(&provider::Table::try_from(table)?)?;
/// assert_eq!(guest.host.as_str(), "laptop");
/// assert_eq!(guest.memory, Size::from_gib(12));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Guest {
    /// The Mac it runs on, a darwin host of the locket.
    pub host: Name,
    /// Its memory, at least [`Guest::MINIMUM_MEMORY`].
    pub memory: Size,
    /// The size its disk grows to.
    pub disk: Size,
    /// Whether it runs virtual machines of its own: the hypervisor gives it `/dev/kvm`.
    #[serde(default)]
    pub nested_virtualization: bool,
}

impl Guest {
    /// The kind a guest's machine table is under.
    pub const KIND: &'static str = "hypervisor";

    /// The platform every guest runs: Linux on its Mac's Apple silicon.
    pub const SYSTEM: Platform = Platform::Aarch64Linux;

    /// The least memory the hypervisor starts a guest with.
    pub const MINIMUM_MEMORY: Size = Size::from_gib(2);
}

impl TryFrom<&provider::Table> for Guest {
    type Error = Error;

    /// Reads a machine table of kind `hypervisor`.
    ///
    /// # Errors
    ///
    /// [`Error::Kind`] for a table of another kind, [`Error::Table`] for one out of the grammar,
    /// and [`Error::Memory`] for memory below [`Guest::MINIMUM_MEMORY`].
    fn try_from(table: &provider::Table) -> Result<Self, Error> {
        if table.kind != Guest::KIND {
            return Err(Error::Kind);
        }
        let guest: Guest = table.value.clone().try_into().map_err(Error::Table)?;
        if guest.memory < Guest::MINIMUM_MEMORY {
            return Err(Error::Memory {
                memory: guest.memory,
            });
        }
        Ok(guest)
    }
}

impl TryFrom<&provider::Host> for Guest {
    type Error = Error;

    /// Reads the guest `host` is.
    ///
    /// # Errors
    ///
    /// As [`Guest::try_from`] of its table; [`Error::Kind`] for a host with no machine table,
    /// and [`Error::System`] for one whose platform is not [`Guest::SYSTEM`].
    fn try_from(host: &provider::Host) -> Result<Self, Error> {
        let table = host.machine.as_ref().ok_or(Error::Kind)?;
        let guest = Guest::try_from(table)?;
        if host.system != Guest::SYSTEM {
            return Err(Error::System {
                system: host.system,
            });
        }
        Ok(guest)
    }
}

/// A number of bytes, written as a whole number and a binary unit, `12GiB`, as the hypervisor
/// reads one.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Size(u64);

/// The binary units a size is written in, largest first.
const UNITS: [(&str, u64); 5] = [
    ("TiB", 1 << 40),
    ("GiB", 1 << 30),
    ("MiB", 1 << 20),
    ("KiB", 1 << 10),
    ("B", 1),
];

impl Size {
    /// Returns the size of `gib` GiB.
    #[must_use]
    pub const fn from_gib(gib: u64) -> Size {
        Size(gib << 30)
    }

    /// Returns the number of bytes.
    #[must_use]
    pub const fn bytes(self) -> u64 {
        self.0
    }
}

impl FromStr for Size {
    type Err = Error;

    /// Reads a whole number and a binary unit: `TiB`, `GiB`, `MiB`, `KiB` or `B`.
    ///
    /// # Errors
    ///
    /// [`Error::Size`] for any other text, and for a size beyond `u64`.
    fn from_str(text: &str) -> Result<Size, Error> {
        let invalid = || Error::Size {
            text: text.to_owned(),
        };
        let digits = text
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(invalid)?;
        let (number, unit) = text.split_at(digits);
        let (_, unit) = UNITS
            .iter()
            .find(|(name, _)| *name == unit)
            .ok_or_else(invalid)?;
        let number: u64 = number.parse().map_err(|_| invalid())?;
        number.checked_mul(*unit).map(Size).ok_or_else(invalid)
    }
}

impl fmt::Display for Size {
    /// Writes the size in the largest binary unit that divides it: `16GiB`, `512MiB`, `0B`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, unit) = UNITS
            .iter()
            .find(|(_, unit)| self.0 != 0 && self.0.is_multiple_of(*unit))
            .unwrap_or(&("B", 1));
        write!(f, "{}{name}", self.0 / unit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guest the machine table `text` states.
    fn guest(text: &str) -> Result<Guest, Error> {
        let table: toml::Table = toml::from_str(text).expect("a table");
        Guest::try_from(&provider::Table::try_from(table).expect("one kind"))
    }

    // A size reads in each binary unit and writes in the largest that divides it.
    #[test]
    fn a_size_reads_its_binary_unit_and_writes_the_largest() {
        for (text, bytes, written) in [
            ("12GiB", 12 << 30, "12GiB"),
            ("2048MiB", 2 << 30, "2GiB"),
            ("1000B", 1000, "1000B"),
            ("0B", 0, "0B"),
        ] {
            let size: Size = text.parse().expect("a size");
            assert_eq!(size.bytes(), bytes, "{text}");
            assert_eq!(size.to_string(), written, "{text}");
        }
        for text in ["12", "GiB", "12GB", "12 GiB", "-1GiB", "99999999999TiB", ""] {
            assert!(
                matches!(text.parse::<Size>(), Err(Error::Size { .. })),
                "{text}"
            );
        }
    }

    // A table of kind `hypervisor` states the Mac, memory and disk, and nothing else; memory is
    // at least the hypervisor's minimum.
    #[test]
    fn a_table_out_of_the_grammar_is_refused() {
        for text in [
            r#"hypervisor = { host = "laptop", memory = "12GiB" }"#,
            r#"hypervisor = { host = "laptop", memory = "12GiB", disk = "64GiB", cpus = 4 }"#,
            r#"hypervisor = { host = "laptop", memory = "12GB", disk = "64GiB" }"#,
            r#"hypervisor = { host = "Laptop!", memory = "12GiB", disk = "64GiB" }"#,
        ] {
            assert!(matches!(guest(text), Err(Error::Table(_))), "{text}");
        }
        let small = guest(r#"hypervisor = { host = "laptop", memory = "1GiB", disk = "64GiB" }"#);
        assert!(matches!(small, Err(Error::Memory { memory }) if memory == Size::from_gib(1)));
        assert!(matches!(
            guest(r#"google-cloud = { zone = "b" }"#),
            Err(Error::Kind)
        ));
    }
}
