//! The seam to the image crate: one narrow call — assemble this host's disk
//! from the UKI, its credential, the declared layout, and optionally a
//! closure for the pool. `palm build` prepares every input and hands them
//! across; the assembly itself lives in `image/`, which is being built in
//! its own wave and joins here.

use std::path::Path;

use anyhow::{Result, bail};
use protocol::Layout;

/// Everything a disk is assembled from. The credential is the encoded
/// `belmont.v1.Credential`; the pool closure, when present, is the host's
/// toplevel to ship so a genesis machine converges with no log to read.
pub struct DiskSpec<'a> {
    pub uki: &'a Path,
    pub credential: &'a [u8],
    pub layout: &'a Layout,
    pub pool: Option<&'a Path>,
    pub out: &'a Path,
}

/// The one operation the image crate serves palm.
pub trait AssembleDisk {
    fn assemble(&self, spec: &DiskSpec<'_>) -> Result<()>;
}

/// The assembler — the seam itself. The image crate's implementation is
/// joined here at merge; until then the seam refuses by naming itself, and
/// it refuses before any expensive build starts.
pub fn assembler() -> Result<Box<dyn AssembleDisk>> {
    bail!(
        "disk assembly: the image crate arrives in its own wave — \
         palm build stops at this seam"
    )
}
