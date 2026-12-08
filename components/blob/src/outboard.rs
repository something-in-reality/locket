//! A blob's post-order bao outboard, built as its upload grows.
//!
//! The outboard is the one [`outboard_post_order`](bao_tree::io::sync::outboard_post_order)
//! computes for the whole content in chunk groups of [`BLOCK`]: the pair of child hashes of each
//! parent node, in post order. A block is hashed once a byte follows it, so no block hashed before
//! the content ends is the root, and every perfect subtree of the blocks hashed is a node of the
//! tree of the whole content. Its pair is written when its last block is hashed, which is its place
//! in post order. [`finish`] hashes the last block and writes the pairs of the tree's right edge,
//! which come last in post order.
//!
//! The outboard is its own state: the blocks hashed and the chaining values of their perfect
//! subtrees are derived from its length and its pairs. An extension that stopped part way
//! continues from the pairs of the perfect subtrees it holds, and so does a [`finish`] of content
//! that was finished before, which writes the right edge again. Content that was finished is not
//! extended: the pairs of its right edge would be read as those of perfect subtrees.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read as _, Seek as _, SeekFrom, Write as _};

use bao_tree::BlockSize;
use blake3::hazmat::{
    ChainingValue, HasherExt as _, Mode, merge_subtrees_non_root, merge_subtrees_root,
};

/// The chunk groups content is hashed and verified in: 16 chunks of 1 KiB, as iroh-blobs uses.
pub(crate) const BLOCK: BlockSize = BlockSize::from_chunk_log(4);

/// The bytes of a [`BLOCK`].
pub(crate) const BLOCK_BYTES: u64 = BLOCK.bytes() as u64;

/// The chunks of a [`BLOCK`].
pub(crate) const BLOCK_CHUNKS: u64 = 1 << BLOCK.chunk_log();

/// The bytes of a pair of child hashes.
const PAIR: u64 = 64;

/// The bytes one buffered read of content takes.
const BUFFER: usize = 1 << 20;

/// The blocks hashed, and the chaining values of their perfect subtrees, largest first.
#[derive(Debug)]
struct Hashed {
    blocks: u64,
    subtrees: Vec<ChainingValue>,
}

/// Hashes the blocks of the `size` bytes of `data` that a byte follows and `outboard` lacks, and
/// appends the pairs of the perfect subtrees they complete.
///
/// `size` only grows from one call to the next, and stays as it is once the outboard is
/// [finished](finish).
///
/// # Errors
///
/// Returns an error where a file cannot be read or written, or `data` holds fewer than `size`
/// bytes.
pub(crate) fn extend(data: &File, outboard: &File, size: u64) -> io::Result<()> {
    hash(data, outboard, size).map(drop)
}

/// Completes the outboard of the `size` bytes of `data`, and returns their hash.
///
/// # Errors
///
/// Returns an error where a file cannot be read or written, or `data` holds fewer than `size`
/// bytes.
pub(crate) fn finish(mut data: &File, outboard: &File, size: u64) -> io::Result<blake3::Hash> {
    let Hashed { blocks, subtrees } = hash(data, outboard, size)?;
    let start = blocks * BLOCK_BYTES;
    let mut last = vec![0; usize::try_from(size - start).expect("the last block fits in memory")];
    data.seek(SeekFrom::Start(start))?;
    data.read_exact(&mut last)?;
    let Some((first, rest)) = subtrees.split_first() else {
        return Ok(blake3::hash(&last));
    };
    let mut writer = BufWriter::new(outboard);
    writer.seek(SeekFrom::End(0))?;
    let mut right = chaining_value(blocks, &last);
    for left in rest.iter().rev() {
        writer.write_all(left)?;
        writer.write_all(&right)?;
        right = merge_subtrees_non_root(left, &right, Mode::Hash);
    }
    writer.write_all(first)?;
    writer.write_all(&right)?;
    writer.flush()?;
    Ok(merge_subtrees_root(first, &right, Mode::Hash))
}

/// Brings the outboard up to the blocks of `size` bytes that a byte follows, and returns them
/// hashed.
fn hash(data: &File, outboard: &File, size: u64) -> io::Result<Hashed> {
    let followed = size.saturating_sub(1) / BLOCK_BYTES;
    let mut hashed = hashed(outboard, followed)?;
    let mut reader = BufReader::with_capacity(BUFFER, data);
    reader.seek(SeekFrom::Start(hashed.blocks * BLOCK_BYTES))?;
    let mut writer = BufWriter::new(outboard);
    writer.seek(SeekFrom::End(0))?;
    let mut block = vec![0; BLOCK.bytes()];
    while hashed.blocks < followed {
        reader.read_exact(&mut block)?;
        let mut value = chaining_value(hashed.blocks, &block);
        hashed.blocks += 1;
        for _ in 0..hashed.blocks.trailing_zeros() {
            let left = hashed.subtrees.pop().expect(
                "the stack holds a subtree for each set bit of the blocks, and a merge pops one \
                 for each trailing zero of the blocks after the next",
            );
            writer.write_all(&left)?;
            writer.write_all(&value)?;
            value = merge_subtrees_non_root(&left, &value, Mode::Hash);
        }
        hashed.subtrees.push(value);
    }
    writer.flush()?;
    Ok(hashed)
}

/// Reads what `outboard` holds of at most `most` blocks, and truncates it to the pairs of their
/// perfect subtrees.
fn hashed(mut outboard: &File, most: u64) -> io::Result<Hashed> {
    let len = outboard.metadata()?.len();
    let held = len / PAIR;
    // The most blocks whose perfect subtrees' pairs are among those held; `pairs` does not
    // decrease.
    let (mut low, mut high) = (0, most);
    while low < high {
        let middle = high - (high - low) / 2;
        if pairs(middle) <= held {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    // A last block alone is a subtree without a pair, and is hashed again.
    let blocks = low & !1;
    if len != pairs(blocks) * PAIR {
        outboard.set_len(pairs(blocks) * PAIR)?;
    }
    let mut subtrees = Vec::new();
    let mut end = 0;
    for level in (1..u64::BITS).rev() {
        let size = 1 << level;
        if blocks & size != 0 {
            end += size - 1;
            let mut pair = [[0; 32]; 2];
            outboard.seek(SeekFrom::Start((end - 1) * PAIR))?;
            outboard.read_exact(pair.as_flattened_mut())?;
            subtrees.push(merge_subtrees_non_root(&pair[0], &pair[1], Mode::Hash));
        }
    }
    Ok(Hashed { blocks, subtrees })
}

/// Returns the pairs of the perfect subtrees of `blocks` blocks.
fn pairs(blocks: u64) -> u64 {
    blocks - u64::from(blocks.count_ones())
}

/// Returns the chaining value of the block numbered `index`, which is not the root.
fn chaining_value(index: u64, block: &[u8]) -> ChainingValue {
    let mut hasher = blake3::Hasher::new();
    hasher.set_input_offset(index * BLOCK_BYTES);
    hasher.update(block);
    hasher.finalize_non_root()
}

#[cfg(test)]
pub(crate) mod tests {
    use bao_tree::BaoTree;
    use bao_tree::io::sync::outboard_post_order;

    use super::*;

    /// Returns `size` bytes of deterministic noise.
    pub(crate) fn content(size: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        (0..size)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    /// Returns the outboard and hash bao-tree computes for `content`.
    fn expected(content: &[u8]) -> (Vec<u8>, blake3::Hash) {
        let mut outboard = Vec::new();
        let tree = BaoTree::new(content.len() as u64, BLOCK);
        let hash = outboard_post_order(content, tree, &mut outboard).unwrap();
        (outboard, hash)
    }

    fn read(mut file: &File) -> Vec<u8> {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.read_to_end(&mut bytes).unwrap();
        bytes
    }

    const B: usize = BLOCK_BYTES as usize;

    /// Sizes around the edges of blocks and of perfect subtrees.
    const SIZES: [usize; 16] = [
        0,
        1,
        1024,
        B - 1,
        B,
        B + 1,
        2 * B,
        2 * B + 1,
        3 * B + 5,
        4 * B,
        7 * B + 100,
        8 * B,
        8 * B + 1,
        16 * B - 1,
        37 * B + 333,
        64 * B,
    ];

    // An outboard extended in uneven writes is bao-tree's, and its root is BLAKE3's hash.
    #[test]
    fn matches_bao_tree() {
        for size in SIZES {
            let content = content(size);
            for piece in [1000, B, 3 * B + 7, 1 << 20] {
                let mut data = tempfile::tempfile().unwrap();
                let outboard = tempfile::tempfile().unwrap();
                let mut written = 0;
                for bytes in content.chunks(piece) {
                    data.seek(SeekFrom::End(0)).unwrap();
                    data.write_all(bytes).unwrap();
                    written += bytes.len() as u64;
                    extend(&data, &outboard, written).unwrap();
                }
                let hash = finish(&data, &outboard, size as u64).unwrap();
                let (expected_outboard, expected_hash) = expected(&content);
                assert_eq!(hash, blake3::hash(&content), "size {size}, piece {piece}");
                assert_eq!(hash, expected_hash, "size {size}, piece {piece}");
                assert_eq!(read(&outboard), expected_outboard, "size {size}, piece {piece}");
            }
        }
    }

    // An outboard cut anywhere, a pair cut through included, is completed to bao-tree's; so is
    // one already finished.
    #[test]
    fn resumes_from_any_prefix() {
        for size in [8 * B + 1, 37 * B + 333] {
            let content = content(size);
            let (expected_outboard, expected_hash) = expected(&content);
            let mut data = tempfile::tempfile().unwrap();
            data.write_all(&content).unwrap();
            for len in (0..=expected_outboard.len()).step_by(32).chain([expected_outboard.len()]) {
                let mut outboard = tempfile::tempfile().unwrap();
                outboard.write_all(&expected_outboard[..len]).unwrap();
                let hash = finish(&data, &outboard, size as u64).unwrap();
                assert_eq!(hash, expected_hash, "size {size}, cut at {len}");
                assert_eq!(read(&outboard), expected_outboard, "size {size}, cut at {len}");
            }
        }
    }
}
