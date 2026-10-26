//! The levels of the seed hierarchy, root to service, as marker types: [`Level`] is the closed set
//! of levels, and [`Parent`] orders them, naming each level's child and the BLAKE3 context its
//! children derive under.

/// A level of the seed hierarchy: [`Root`], [`Cluster`], [`Host`] or [`Service`].
///
/// The trait is sealed, so these four types are its only implementors. A [`Seed`](crate::Seed)
/// and an [`Id`](crate::Id) carry their level as a type parameter, and every method shared by all
/// levels is written once over `L: Level`.
pub trait Level: private::Sealed {
    /// The level's name, as `Debug` writes it: `Host`.
    const NAME: &'static str;
}

/// A level whose seeds derive the seeds of the next level, [`Parent::Child`].
///
/// [`Seed::child`](crate::Seed::child) is written once over `L: Parent`. [`Service`] implements
/// [`Level`] alone: it is the last level.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed, Service};
///
/// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
/// let service: Seed<Service> = host.child(&"log".parse()?);
/// # Ok::<(), identity::Error>(())
/// ```
///
/// Deriving below a service fails to compile:
///
/// ```compile_fail,E0599
/// use identity::{Root, Seed, Service};
///
/// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
/// let service: Seed<Service> = host.child(&"log".parse()?);
/// let below = service.child(&"next".parse()?);
/// # Ok::<(), identity::Error>(())
/// ```
pub trait Parent: Level {
    /// The level of the seeds this level derives.
    type Child: Level;

    /// The BLAKE3 `derive_key` context of this level's children: hardcoded, globally unique and
    /// application-specific, in BLAKE3's `"[application] [timestamp] [purpose]"` form.
    const CONTEXT: &'static str;
}

/// The root level: the operator's seed, which derives every cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Root {}

/// The cluster level: the cluster's seed, which derives its hosts. Its endpoint is the
/// operator's endpoint in the cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cluster {}

/// The host level: one machine's seed, which derives its services.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host {}

/// The service level: one service's seed on one host, the last level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Service {}

impl Level for Root {
    const NAME: &'static str = "Root";
}

impl Level for Cluster {
    const NAME: &'static str = "Cluster";
}

impl Level for Host {
    const NAME: &'static str = "Host";
}

impl Level for Service {
    const NAME: &'static str = "Service";
}

impl Parent for Root {
    type Child = Cluster;
    const CONTEXT: &'static str = "belmont 2026-10-01 cluster seed";
}

impl Parent for Cluster {
    type Child = Host;
    const CONTEXT: &'static str = "belmont 2026-10-01 host seed";
}

impl Parent for Host {
    type Child = Service;
    const CONTEXT: &'static str = "belmont 2026-10-01 service seed";
}

mod private {
    /// The supertrait that restricts [`Level`](super::Level) to this crate's four levels.
    pub trait Sealed {}

    impl Sealed for super::Root {}
    impl Sealed for super::Cluster {}
    impl Sealed for super::Host {}
    impl Sealed for super::Service {}
}
