//! Every gcp value palm decides rather than derives, in one place, each with
//! the sentence that says why it is that value. The facts that differ per
//! host are the placement table's (`machine-type`, `zone`, `disk-gb`); the
//! region derives from the hosts' zones and the project from the environment,
//! so neither appears here.

/// The boot disk's floor, in gigabytes, when a placement declares no
/// `disk-gb`. The pool is the last partition and grows into whatever disk the
/// machine turns out to have, so this is a minimum and never a claim: the
/// render raises it to the image's own size whenever that is larger.
pub const DISK_GB: u64 = 20;

/// The boot disk's kind. E2 machines take pd-standard, pd-balanced or pd-ssd
/// and no Hyperdisk at all; pd-standard is HDD-backed and would make a nix
/// store miserable to realise onto, and pd-ssd is pure cost for a store that
/// is read once per switch. The choice is a property of the machine family,
/// not of a cluster.
pub const DISK_TYPE: &str = "pd-balanced";

/// The subnet the cluster's instances sit in: 4094 addresses in a private
/// range nothing else in the project uses. It becomes a knob the day belmont
/// peers a VPC, which is a design change and not a configuration one.
pub const CIDR: &str = "10.0.0.0/20";

/// The firewall is the mesh, stated: ingress from anywhere, QUIC's protocol
/// and no port, because a host's port is ephemeral. No tags and no ssh — the
/// serial console is the one out-of-band route. A cluster that narrowed this
/// would not run, so it is not a knob.
pub const MESH_DIRECTION: &str = "INGRESS";
pub const MESH_SOURCE: &str = "0.0.0.0/0";
pub const MESH_PROTOCOL: &str = "udp";

/// Every instance takes an ephemeral external address. Without one it has no
/// route out at all and iroh never reaches a relay; there is no Cloud NAT in
/// the design. Named because it is not free: an in-use external IPv4 is
/// about $3.65 a month, roughly 30% of an e2-small's own cost, and it appears
/// in no per-instance price anyone would look up.
pub const EXTERNAL_IP: &str = "ephemeral";

/// Secure boot is declared off rather than left to a default that may move.
/// The UKI is unsigned, so turning it on does not harden the host — it stops
/// it booting. vTPM and integrity monitoring stay on: they cost nothing and
/// they are what makes the console's attestation readable.
pub const SECURE_BOOT: bool = false;

/// The one guest feature the image claims. The disk boots through
/// systemd-stub, which is UEFI and nothing else; SECURE_BOOT is never
/// claimed, for the reason above.
pub const UEFI_COMPATIBLE: &str = "UEFI_COMPATIBLE";

/// The serial console, enabled and logged on every instance. It is what an
/// operator has when the mesh is what is broken, and the guest is built to
/// speak on it (`belmont-nixos/nix/boot.nix` puts the kernel on ttyS0).
pub const SERIAL_ENABLE: &str = "serial-port-enable";
pub const SERIAL_LOGGING: &str = "serial-port-logging-enable";

/// Left on, the provider writes an attribution label of its own into every
/// resource, and the import round trip stops being clean — which is the one
/// property a stateless apply rests on.
pub const ATTRIBUTION_LABEL: bool = false;

/// The provider the render is written against, pinned. Every apply throws its
/// state away, so the render and the provider reading it are the whole of what
/// makes an apply reproducible; a floating version would break exactly that.
/// This is a lockfile entry in spirit — bump it deliberately.
pub const PROVIDER_SOURCE: &str = "hashicorp/google";
pub const PROVIDER_VERSION: &str = "7.41.0";

/// The artifact store's class. The object lives for the minutes between
/// upload and import; Nearline and Coldline carry minimum-duration charges
/// that make them more expensive for exactly that life.
pub const STORAGE_CLASS: &str = "STANDARD";

/// The store's backstop: an artifact outlives the image it becomes only when
/// an apply fails between the two, and this collects that one.
pub const LIFECYCLE_AGE_DAYS: u64 = 1;

/// Soft delete, declared off. Buckets have inherited seven days of it since
/// 2024, and soft-deleted bytes are billed at standard rates for the whole
/// window — so a multi-gigabyte artifact deleted the moment its image exists
/// would still be paid for a week, on every changed build. The artifact is
/// content-addressed and rebuildable, so a deleted object has nothing to
/// recover.
pub const SOFT_DELETE_SECONDS: &str = "0";

/// The widest a bucket name may be.
const WIDEST_BUCKET: usize = 63;

/// The artifact store's name. Buckets are a global namespace, so the project
/// is what makes the name available — and is therefore part of it.
pub fn bucket(prefix: &str, cluster: &str, project: &str) -> anyhow::Result<String> {
    let name = format!("{prefix}-{cluster}-{project}");
    if name.len() > WIDEST_BUCKET {
        anyhow::bail!(
            "the artifact store would be named `{name}`, {} characters; a bucket name takes \
             at most {WIDEST_BUCKET} — shorten the cluster name in cluster.toml, then run \
             palm apply",
            name.len()
        );
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_is_named_for_its_cluster_and_project() {
        assert_eq!(
            bucket("belmont", "dev", "nodal-cogency-503823-d1").unwrap(),
            "belmont-dev-nodal-cogency-503823-d1"
        );
        assert!(bucket("belmont", "dev", &"p".repeat(60)).is_err());
    }
}
