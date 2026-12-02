//! The levels of the seed hierarchy, root to host, and the log's seed beside the hosts, as marker
//! types: [`Level`] is the closed set of levels, and [`Parent`] orders them, naming each level's
//! child and the BLAKE3 context its children derive under.

/// A level of the seed hierarchy: [`Root`], [`Cluster`], [`Host`] or [`Log`].
///
/// The trait is sealed, so these four types are its only implementors. A [`Seed`](crate::Seed)
/// and an [`Id`](crate::Id) carry their level as a type parameter, and every method shared by all
/// levels is written once over `L: Level`. Public as the bound of `Seed<L>`'s and `Id<L>`'s
/// methods.
pub trait Level: private::Sealed {
    /// The level's name, as `Debug` writes it: `Host`. Public as a member of the sealed trait,
    /// which only this crate implements.
    const NAME: &'static str;
}

/// A level whose seeds derive the seeds of the next level, [`Parent::Child`].
///
/// [`Seed::child`](crate::Seed::child) is written once over `L: Parent`. [`Host`] implements
/// [`Level`] alone: it is the last level.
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
    /// The level of the seeds this level derives. Public as the level of
    /// [`Seed::child`](crate::Seed::child)'s seed.
    type Child: Level;

    /// The BLAKE3 `derive_key` context of this level's children: hardcoded, globally unique and
    /// application-specific, in BLAKE3's `"[application] [timestamp] [purpose]"` form. Public as a
    /// member of the sealed trait, which only this crate implements.
    const CONTEXT: &'static str;
}

/// The root level: the seed of whoever runs `belmont`, which derives every cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Root {}

/// The cluster level: the cluster's seed, which derives its hosts. Its endpoint key signs the
/// endpoint id of each `belmont` process the cluster's hosts admit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cluster {}

/// The host level: one machine's seed, the last level, whose endpoint key is the host's one
/// endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host {}

/// The log's seed: one per cluster, derived from the cluster's seed apart from its hosts
/// ([`Seed::log`](crate::Seed::log)). Its endpoint key binds the endpoint the log is served on,
/// so its id names the log whichever host serves it.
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

impl Parent for Root {
    type Child = Cluster;
    const CONTEXT: &'static str = "belmont 2026-10-01 cluster seed";
}

impl Parent for Cluster {
    type Child = Host;
    const CONTEXT: &'static str = "belmont 2026-10-01 host seed";
}

/// The supertrait that restricts [`Level`] to this crate's three levels, and names the BLAKE3
/// `derive_key` contexts of each level's keys, so the keys of a seed are a function of its level
/// and its bytes.
pub(crate) mod private {
    /// The sealed supertrait of [`Level`](super::Level), with each level's key contexts.
    pub trait Sealed {
        /// The context of a seed's ed25519 endpoint key.
        const ENDPOINT_KEY: &'static str;
        /// The context of a seed's 64-byte AES-256-SIV sealing key.
        const SEALING_KEY: &'static str;
    }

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
