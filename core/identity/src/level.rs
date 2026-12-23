//! The levels of the seed hierarchy as marker types, [`Level`] and [`Parent`].

/// A level of the seed hierarchy: [`Root`], [`Locket`], [`Host`] or [`Component`].
///
/// A [`Seed`](crate::Seed) and an [`Id`](crate::Id) take their level as a type parameter.
pub trait Level {
    /// The name of the level, as formatted by `Debug`, such as `Host`.
    const NAME: &'static str;

    /// The context of a seed's ed25519 endpoint key.
    const ENDPOINT_KEY: &'static str;

    /// The context of a seed's 64-byte AES-256-SIV sealing key.
    const SEALING_KEY: &'static str;
}

/// A level whose seeds derive the seeds of the next level, [`Parent::Child`].
///
/// [`Host`] and [`Component`] are not parents: a host derives its components' seeds by
/// [`Seed::component`](crate::Seed::component).
///
/// # Examples
///
/// ```
/// use identity::{Host, Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?);
/// let host: Seed<Host> = locket.child(&"server".parse()?);
/// # Ok::<(), identity::Error>(())
/// ```
///
/// Deriving below a host fails to compile:
///
/// ```compile_fail,E0599
/// use identity::{Host, Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?);
/// let host: Seed<Host> = locket.child(&"server".parse()?);
/// let below = host.child(&"log".parse()?);
/// # Ok::<(), identity::Error>(())
/// ```
pub trait Parent: Level {
    /// The level of this level's children.
    type Child: Level;

    /// The BLAKE3 `derive_key` context of this level's children, in BLAKE3's
    /// `"[application] [timestamp] [purpose]"` form.
    const CONTEXT: &'static str;
}

/// The root level: a person's seed, from which the seed of each of their lockets is derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Root {}

/// The locket level: the seed of a locket, from which the seeds of its hosts are derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Locket {}

/// The host level: the seed of one machine, whose endpoint key is the host's endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host {}

/// The component level: the seed of a component that a host runs, which the host derives from
/// the component's name ([`Seed::component`](crate::Seed::component)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Component {}

// Every key, id and sealed value derives from these bytes.
impl Level for Root {
    const NAME: &'static str = "Root";
    const ENDPOINT_KEY: &'static str = "locket 2026-12-04 root endpoint key";
    const SEALING_KEY: &'static str = "locket 2026-12-04 root sealing key";
}

impl Level for Locket {
    const NAME: &'static str = "Locket";
    const ENDPOINT_KEY: &'static str = "locket 2026-12-04 locket endpoint key";
    const SEALING_KEY: &'static str = "locket 2026-12-04 locket sealing key";
}

impl Level for Host {
    const NAME: &'static str = "Host";
    const ENDPOINT_KEY: &'static str = "locket 2026-12-04 host endpoint key";
    const SEALING_KEY: &'static str = "locket 2026-12-04 host sealing key";
}

impl Level for Component {
    const NAME: &'static str = "Component";
    const ENDPOINT_KEY: &'static str = "locket 2026-12-04 unit endpoint key";
    const SEALING_KEY: &'static str = "locket 2026-12-04 unit sealing key";
}

impl Parent for Root {
    type Child = Locket;
    const CONTEXT: &'static str = "locket 2026-12-04 locket seed";
}

impl Parent for Locket {
    type Child = Host;
    const CONTEXT: &'static str = "locket 2026-12-04 host seed";
}
