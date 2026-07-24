//! The deploy-plane protocol: palm publishes instructions, the member daemon
//! publishes outcomes. Protobuf messages with stable field ids; the log
//! carries them.

/// The build-instruction topic; the builder member consumes it.
pub const BUILD: &str = "build";
/// The instruction topic; each member consumes it under its host name.
pub const DEPLOY: &str = "deploy";
/// The outcome topic; anything observing deploys consumes it.
pub const STATUS: &str = "status";

/// Converge `host` to `closure` — a `/nix/store` toplevel the host can
/// realise (locally present, or substitutable). `rev` records the data-repo
/// revision the closure was built from; the daemon realises by store path.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Deploy {
    #[prost(string, tag = "1")]
    pub host: String,
    #[prost(string, tag = "2")]
    pub closure: String,
    #[prost(string, tag = "3")]
    pub rev: String,
}

impl prost::Name for Deploy {
    const NAME: &'static str = "Deploy";
    const PACKAGE: &'static str = "palm.v1";
}

/// The observed outcome of acting on a [`Deploy`].
#[derive(Clone, PartialEq, prost::Message)]
pub struct Status {
    #[prost(string, tag = "1")]
    pub host: String,
    #[prost(string, tag = "2")]
    pub closure: String,
    #[prost(bool, tag = "3")]
    pub ok: bool,
    #[prost(string, tag = "4")]
    pub detail: String,
}

impl prost::Name for Status {
    const NAME: &'static str = "Status";
    const PACKAGE: &'static str = "palm.v1";
}

/// Build every host of `cluster` at `rev` of the repo at `url`, push the
/// closures to the cache, and publish a [`Deploy`] per host. What `palm
/// deploy` publishes when the cluster names a builder — palm sheds building.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Build {
    #[prost(string, tag = "1")]
    pub cluster: String,
    #[prost(string, tag = "2")]
    pub url: String,
    #[prost(string, tag = "3")]
    pub rev: String,
}

impl prost::Name for Build {
    const NAME: &'static str = "Build";
    const PACKAGE: &'static str = "palm.v1";
}
