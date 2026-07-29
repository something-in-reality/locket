//! The lock — the seam, named and empty. The lock is protocol-owned: it is
//! written by `palm apply` and read by the composer and `palm check`, an
//! agreement between the Rust that authors it and the Nix that reads it.
//! Its schema is settled by the composer rebuild; types land here when that
//! design closes, and nowhere else.
//!
//! Two rulings already bind whatever lands: the lock stores resolutions,
//! never derivations — nothing in it may be computable from the seed or the
//! declaration — and it carries the disk [`Layout`](crate::Layout) for the
//! module that mounts and grows the pool.
