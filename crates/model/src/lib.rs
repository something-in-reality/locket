//! model — the cluster as data: the model and the one reader.
//!
//! Pure, effect-free logic. The model is the internal contract (Manifest →
//! Lock); `resolve` is the one reader that walks the data repo and resolves
//! the cluster into the lock. The cloud render lives in the `cloud` crate;
//! effects live with whichever shell hosts this library.

mod model;
pub mod resolve;

pub use model::*;
