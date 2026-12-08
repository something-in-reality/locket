//! `greedy`: handles `proof:notes@1`, and imports `wasi:filesystem`, which its world does not
//! state.

use locket::{Record, Refusal};
use types::Note;

locket::component! {
    "proof:notes/handle" => noted,
}

async fn noted(_note: Record<Note>) -> Result<(), Refusal> {
    let _ = wasip3::filesystem::preopens::get_directories();
    Ok(())
}
