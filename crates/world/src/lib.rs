//! world — the cluster as data: the model, the one reader, the cloud render.
//!
//! Pure, effect-free logic. `model` is the internal contract (Manifest →
//! World); `worldgen` is the one reader that walks the data repo and plans
//! the world; `cloud` renders cloud-resource declarations to OpenTofu JSON.
//! Effects live with whichever shell hosts this library.

pub mod cloud;
pub mod model;
pub mod worldgen;
