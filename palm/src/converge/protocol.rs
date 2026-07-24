//! The deploy-plane protocol: push publishes the Build instruction, the
//! builder member publishes a Deploy per host, every member publishes its
//! outcome. Protobuf messages with stable field ids; the log carries them.

/// The build-instruction topic; the builder member consumes it.
pub const BUILD: &str = "build";
/// The instruction topic; each member consumes it under its host name.
pub const DEPLOY: &str = "deploy";
/// The outcome topic; anything observing deploys consumes it.
pub const STATUS: &str = "status";
/// The closure-fact topic: one [`PathInfo`] per store path the builder
/// ingests; every member's store module folds it into its index.
pub const CLOSURE: &str = "closure";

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

/// One store path of a built closure: its narinfo fields plus the blob ref
/// of its NAR bytes in the blob store. Idempotent by `store_hash` — the hash
/// determines the path's content, so re-publication repeats the same fact.
/// The fact never names a location; holders come from the lock.
#[derive(Clone, PartialEq, prost::Message)]
pub struct PathInfo {
    /// The full `/nix/store/<hash>-<name>` path.
    #[prost(string, tag = "1")]
    pub store_path: String,
    /// The path's 32-character store hash — the narinfo name and index key.
    #[prost(string, tag = "2")]
    pub store_hash: String,
    /// SRI hash of the NAR (`sha256-…`).
    #[prost(string, tag = "3")]
    pub nar_hash: String,
    #[prost(uint64, tag = "4")]
    pub nar_size: u64,
    /// References as store-path base names.
    #[prost(string, repeated, tag = "5")]
    pub references: Vec<String>,
    #[prost(string, repeated, tag = "6")]
    pub signatures: Vec<String>,
    /// Content-address assertion, when the path is content-addressed.
    #[prost(string, optional, tag = "7")]
    pub ca: Option<String>,
    /// BLAKE3 hash (hex) of the NAR bytes in the blob store.
    #[prost(string, tag = "8")]
    pub blob_hash: String,
    #[prost(uint64, tag = "9")]
    pub blob_size: u64,
}

impl prost::Name for PathInfo {
    const NAME: &'static str = "PathInfo";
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
