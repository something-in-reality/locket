//! The levels of the seeds, as marker types.

pub trait Level {
    const NAME: &'static str;

    const ENDPOINT_KEY: &'static str;

    const SEALING_KEY: &'static str;
}

pub trait Parent: Level {
    type Child: Level;

    const CONTEXT: &'static str;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Root {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Locket {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host {}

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
