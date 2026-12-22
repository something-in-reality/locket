//! The codec, as the fuzz target `codec` runs it, and the kernel's wasmtime, through which the
//! target writes its component, so that its version is pinned once. Only cargo-fuzz sets
//! `cfg(fuzzing)`.

pub use wasmtime;
use wasmtime::Store;
use wasmtime::component::Val;
use wasmtime::component::types::Type;

use crate::{Message, codec};

/// Returns the values of `types`, in `store`, that `message` carries, or `None` if it is refused.
pub fn decode(store: &mut Store<()>, message: Message, types: &[Type]) -> Option<Vec<Val>> {
    codec::decode(store, message, types).ok()
}

/// Returns the message that carries `values`, of `types`, or `None` if a value is not of its type.
pub fn encode(store: &mut Store<()>, values: &[Val], types: &[Type]) -> Option<Message> {
    codec::encode(store, values, types).ok()
}
