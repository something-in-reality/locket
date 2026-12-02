//! The levels of the seed hierarchy as marker types, [`Level`] and [`Parent`].

/// A level of the seed hierarchy: [`Root`], [`Cluster`], [`Host`] or [`Log`].
///
/// The trait is sealed: these four types are its only implementors. A [`Seed`](crate::Seed) and an
/// [`Id`](crate::Id) carry their level as a type parameter.
pub trait Level: private::Sealed {
    /// The level's name, as `Debug` writes it: `Host`.
    const NAME: &'static str;
}

/// A level whose seeds derive the seeds of the next level, [`Parent::Child`].
///
/// [`Host`] and [`Log`] are not parents.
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

/// The root level: the seed of whoever runs `locket`, which derives every locket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Root {}

/// The locket level: the locket's seed, which derives its hosts and the log's seed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cluster {}

/// The host level: one machine's seed, whose endpoint key is the host's endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host {}

/// The log's seed, one per cluster ([`Seed::log`](crate::Seed::log)).
///
/// Its endpoint key binds the endpoint the log is served on, so its id names the log whichever
/// host serves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Log {}

impl Level for Root {
    const NAME: &'static str = "Root";
}

impl Level for Cluster {
    const NAME: &'static str = "Cluster";
}

impl Level for Host {
    const NAME: &'static str = "Host";
}

impl Level for Log {
    const NAME: &'static str = "Log";
}

// Historical constants: every key, id and sealed value derives from these bytes.
impl Parent for Root {
    type Child = Cluster;
    const CONTEXT: &'static str = "belmont 2026-10-01 cluster seed";
}

impl Parent for Cluster {
    type Child = Host;
    const CONTEXT: &'static str = "belmont 2026-10-01 host seed";
}

/// The sealed supertrait of [`Level`].
pub(crate) mod private {
    /// The sealed supertrait of [`Level`](super::Level), with each level's key contexts.
    pub trait Sealed {
        /// The context of a seed's ed25519 endpoint key.
        const ENDPOINT_KEY: &'static str;
        /// The context of a seed's 64-byte AES-256-SIV sealing key.
        const SEALING_KEY: &'static str;
    }

    // Historical constants: every key, id and sealed value derives from these bytes.
    impl Sealed for super::Root {
        const ENDPOINT_KEY: &'static str = "belmont 2026-10-01 endpoint key";
        const SEALING_KEY: &'static str = "belmont 2026-10-01 sealing key";
    }

    impl Sealed for super::Cluster {
        const ENDPOINT_KEY: &'static str = "belmont 2026-11-19 cluster endpoint key";
        const SEALING_KEY: &'static str = "belmont 2026-11-19 cluster sealing key";
    }

    impl Sealed for super::Host {
        const ENDPOINT_KEY: &'static str = "belmont 2026-11-19 host endpoint key";
        const SEALING_KEY: &'static str = "belmont 2026-11-19 host sealing key";
    }

    impl Sealed for super::Log {
        const ENDPOINT_KEY: &'static str = "belmont 2026-12-02 log endpoint key";
        const SEALING_KEY: &'static str = "belmont 2026-12-02 log sealing key";
    }
}
