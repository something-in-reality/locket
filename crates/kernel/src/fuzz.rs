//! The codec, as the fuzz target `codec` runs it, and the kernel's wasmtime, through which the
//! target writes its component, so that its version is pinned once. Only cargo-fuzz sets
//! `cfg(fuzzing)`.

use futures::stream::{self, StreamExt as _};
pub use wasmtime;
use wasmtime::Store;
use wasmtime::component::Val;
use wasmtime::component::types::Type;

/// Decodes `bytes`, the postcard encoding of values of `types` as a request carries them, and
/// returns the values, or `None` if the bytes are refused. Each stream among the values is an
/// empty stream of `store`.
pub fn decode(store: &mut Store<()>, bytes: &[u8], types: &[Type]) -> Option<Vec<Val>> {
    let mut stream = |ended| crate::pipe::into(&mut *store, stream::empty().boxed(), ended);
    crate::codec::decode(bytes, types, &mut stream).ok()
}

/// Returns the postcard encoding of `values`, of `types`, or `None` if a value is not of its
/// type. Each stream among the values is dropped.
pub fn encode(values: &[Val], types: &[Type]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    crate::codec::encode(values, types, &mut bytes, &mut |_, _| Ok(())).ok()?;
    Some(bytes)
}

/// Returns whether a kernel carries values of `ty` between hosts, and so links a function whose
/// parameters are of `ty`.
pub fn carried(ty: &Type) -> bool {
    crate::codec::carried(ty).is_ok()
}
