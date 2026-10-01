//! The per-host input: one host's composition and where the cluster's services are, which is the
//! whole of what nix reads of a declaration. Every derivation composition needs happens here: a `~`
//! expanded for the users that carry it, ownership and ancestors from tree position, each sealed
//! copy and the associated data that opens it, the homes that persist, and the roles this host
//! holds. compose renders and walks nothing.

use std::collections::BTreeSet;

use identity::{EndpointId, Id, Name, Service};
use serde::Serialize;

use crate::host::Location;
use crate::remote::{Remote, Repositories};
use crate::resolution::{Nixpkgs, object_id};

/// What one host builds from: its composition and the cluster's topology, rendered as JSON for
/// nix by any serde serializer.
///
/// [`Declaration::input`](crate::Declaration::input) returns one. The input is a function of the
/// declaration, its resolutions and the tree it was read from, and holds no path of the machine
/// that read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Input<'a> {
    pub(crate) spec: Spec<'a>,
    pub(crate) topology: Topology,
}

/// One host's composition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Spec<'a> {
    /// The host this composition is for.
    pub(crate) host: &'a Name,
    /// The nix system the host builds for.
    pub(crate) system: &'static str,
    /// Where the host exists.
    pub(crate) location: &'a Location,
    /// The `fetchTree` node of the nixpkgs pin.
    pub(crate) nixpkgs: Fetch<'a>,
    /// The `.nix` fragments nix imports, repository-relative, in placement order.
    pub(crate) modules: Vec<&'a str>,
    /// `pkgs.<name>` for each.
    pub(crate) packages: BTreeSet<&'a str>,
    /// The files the host places.
    pub(crate) files: Vec<File<'a>>,
    /// The homes that persist: one per user.
    pub(crate) persist: Vec<String>,
    /// The roles this host holds.
    pub(crate) roles: Roles<'a>,
}

/// The `fetchTree` node nix fetches the nixpkgs pin through, which verifies the NAR hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fetch<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    owner: &'static str,
    repo: &'static str,
    #[serde(with = "object_id")]
    rev: gix::ObjectId,
    #[serde(rename = "narHash")]
    nar_hash: &'a belmont_nix::NixHash,
}

impl<'a> From<&'a Nixpkgs> for Fetch<'a> {
    /// Returns the pin as the `github` fetcher's node.
    fn from(pin: &'a Nixpkgs) -> Self {
        Fetch {
            kind: "github",
            owner: "NixOS",
            repo: "nixpkgs",
            rev: pin.revision,
            nar_hash: &pin.hash,
        }
    }
}

/// One placed file: its source, where it lands, its owner, the ancestors created on the way, and
/// for a sealed file the copy and its mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct File<'a> {
    /// The file's repository-relative path.
    pub(crate) src: &'a str,
    /// Where it lands on this host, absolute.
    pub(crate) path: String,
    /// The owner of the destination.
    pub(crate) owner: &'a str,
    /// The group the destination belongs to.
    pub(crate) group: &'static str,
    /// The ancestors created on the way to the destination.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) dirs: Vec<Directory>,
    /// The sealed half, for a `.secret` alone.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub(crate) sealed: Option<Sealed>,
}

/// A sealed file's copy for this host, the destination its associated data names, and the mode
/// its plaintext lands at. The host opens the copy under its seed with `[src, destination]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Sealed {
    /// The copy's repository-relative path.
    pub(crate) copy: String,
    /// The destination as the tree states it, which the copy's associated data names.
    pub(crate) destination: String,
    /// The mode the plaintext lands at.
    pub(crate) mode: &'static str,
}

/// A directory a placement creates on the way to its destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Directory {
    /// The directory's absolute path.
    pub(crate) path: String,
    /// The mode it is created with.
    pub(crate) mode: &'static str,
}

/// The roles this host holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Roles<'a> {
    /// Whether this host holds the log.
    pub(crate) log: bool,
    /// The object store, where this host holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) object: Option<Object>,
    /// The builder, where this host holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) builder: Option<Builder<'a>>,
}

/// The object store as this host runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Object {
    /// The days a superseded blob is kept.
    #[serde(rename = "grace-days")]
    pub(crate) grace_days: u32,
}

/// The builder as this host runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Builder<'a> {
    /// nix `--max-jobs`.
    pub(crate) jobs: u32,
    /// nix `--cores`; 0 gives each job the machine.
    pub(crate) cores: u32,
    /// Where the builder fetches the infra repository and belmont, and the host keys it pins.
    pub(crate) repositories: &'a Repositories<Remote>,
    /// Every system the cluster's hosts build for.
    pub(crate) systems: BTreeSet<&'static str>,
    /// The read keys the builder's unit loads, by repository.
    pub(crate) credentials: Repositories<Credential>,
}

/// A credential a unit loads: the copy this host opens with `[src, destination]`, the destination
/// being the credential's name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Credential {
    /// What the plaintext is: the name the root derives the read key under.
    pub(crate) src: &'static str,
    /// The credential's name in the unit.
    pub(crate) destination: &'static str,
    /// The copy's repository-relative path.
    pub(crate) copy: String,
}

/// Where the cluster's services are, and its members: what every host's closure names.
///
/// Each role's list holds the ids of the services carrying it out; `members` holds every host's
/// id and every service's id, the endpoints a host admits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Topology {
    /// The log's service.
    pub log: Vec<Id<Service>>,
    /// The object stores' services.
    pub object: Vec<Id<Service>>,
    /// The builder's service.
    pub builder: Vec<Id<Service>>,
    /// Every host's and every service's endpoint id, sorted.
    pub members: Vec<EndpointId>,
}
