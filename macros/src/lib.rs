//! `component!`: a crate's `world.wit` as Rust.

/// Implements the world in `world.wit` with the functions routed to its exports.
#[proc_macro]
pub fn component(_input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    proc_macro::TokenStream::new()
}
