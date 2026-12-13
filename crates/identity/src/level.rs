//! The levels of the seed hierarchy as marker types, [`Level`] and [`Parent`].

/// A level of the seed hierarchy: [`Root`], [`Locket`], [`Host`] or [`Component`].
///
/// The trait is sealed: these four types are its only implementors. A [`Seed`](crate::Seed) and an
/// [`Id`](crate::Id) take their level as a type parameter.
pub trait Level: private::Sealed {
    /// The name of the level, as formatted by `Debug`, such as `Host`.
    const NAME: &'static str;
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
/// let host: Seed<Host> = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
/// # Ok::<(), identity::Error>(())
/// ```
///
/// Deriving below a host fails to compile:
///
/// ```compile_fail,E0599
/// use identity::{Host, Root, Seed};
///
/// let host: Seed<Host> = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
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

/// The root level: the seed of the operator who runs `locket`, from which every locket seed is
/// derived.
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

impl Level for Root {
    const NAME: &'static str = "Root";
}

impl Level for Locket {
    const NAME: &'static str = "Locket";
}

impl Level for Host {
    const NAME: &'static str = "Host";
}

impl Level for Component {
    const NAME: &'static str = "Component";
}

// Every key, id and sealed value derives from these bytes.
impl Parent for Root {
    type Child = Locket;
    const CONTEXT: &'static str = "locket 2026-12-04 locket seed";
}

impl Parent for Locket {
    type Child = Host;
    const CONTEXT: &'static str = "locket 2026-12-04 host seed";
}

/// The sealed supertrait of [`Level`].
pub(crate) mod private {
    /// The sealed supertrait of [`Level`](super::Level), with the key contexts of each level.
    pub trait Sealed {
        /// The context of a seed's ed25519 endpoint key.
        const ENDPOINT_KEY: &'static str;
        /// The context of a seed's 64-byte AES-256-SIV sealing key.
        const SEALING_KEY: &'static str;
    }

    // Every key, id and sealed value derives from these bytes.
    impl Sealed for super::Root {
        const ENDPOINT_KEY: &'static str = "locket 2026-12-04 root endpoint key";
        const SEALING_KEY: &'static str = "locket 2026-12-04 root sealing key";
    }

    impl Sealed for super::Locket {
        const ENDPOINT_KEY: &'static str = "locket 2026-12-04 locket endpoint key";
        const SEALING_KEY: &'static str = "locket 2026-12-04 locket sealing key";
    }

    impl Sealed for super::Host {
        const ENDPOINT_KEY: &'static str = "locket 2026-12-04 host endpoint key";
        const SEALING_KEY: &'static str = "locket 2026-12-04 host sealing key";
    }

    impl Sealed for super::Component {
        const ENDPOINT_KEY: &'static str = "locket 2026-12-04 unit endpoint key";
        const SEALING_KEY: &'static str = "locket 2026-12-04 unit sealing key";
    }
}
