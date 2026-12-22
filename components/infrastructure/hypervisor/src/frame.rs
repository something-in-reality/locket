//! A disk as one zstd frame (RFC 8878) whose blocks are stored as they are, but for its zeros.
//!
//! `hypervisor apply --image -` takes the end of its standard input for the end of a raw image, so a
//! raw disk cut short would become a guest's. A zstd frame says where it ends, and the hypervisor
//! makes no disk of one that is cut short. Nothing is compressed: the disk crosses a pipe.

use infrastructure::disk::Run;

/// The frame's first bytes: the magic number, a descriptor of a frame with a window and an
/// eight-byte content size, and a window of 128 KiB, the size of its largest block.
const HEADER: [u8; 6] = [0x28, 0xb5, 0x2f, 0xfd, 0xc0, 0x38];

/// The maximum number of bytes in a block.
const BLOCK: usize = 128 << 10;

/// The last block of the frame, which is empty.
const LAST: [u8; 3] = [1, 0, 0];

/// The type of a block that holds its bytes as they are.
const RAW: u32 = 0;

/// The type of a block that holds one byte, repeated.
const REPEATED: u32 = 1;

/// A frame being written, of a disk of `size` bytes.
#[derive(Debug)]
pub(crate) struct Frame {
    size: u64,
    /// The disk's bytes written.
    written: u64,
}

impl Frame {
    /// Begins the frame of a disk of `size` bytes, and returns it with its first bytes.
    pub(crate) fn new(size: u64) -> (Frame, Vec<u8>) {
        let mut header = HEADER.to_vec();
        header.extend(size.to_le_bytes());
        (Frame { size, written: 0 }, header)
    }

    /// Returns the frame's bytes for the disk's next `run`, with zeros up to where it begins.
    pub(crate) fn run(&mut self, (at, run): Run) -> Vec<u8> {
        let mut frame = Vec::new();
        zeros(&mut frame, at - self.written);
        for block in run.chunks(BLOCK) {
            if block.iter().all(|&byte| byte == 0) {
                zeros(&mut frame, block.len() as u64);
            } else {
                header(&mut frame, RAW, block.len());
                frame.extend_from_slice(block);
            }
        }
        self.written = at + run.len() as u64;
        frame
    }

    /// Ends the frame, with zeros up to the disk's size, and returns its last bytes.
    pub(crate) fn finish(self) -> Vec<u8> {
        let mut frame = Vec::new();
        zeros(&mut frame, self.size - self.written);
        frame.extend(LAST);
        frame
    }
}

/// Appends `length` zeros to `frame`.
fn zeros(frame: &mut Vec<u8>, length: u64) {
    let mut left = length;
    while left > 0 {
        let block = left.min(BLOCK as u64);
        header(frame, REPEATED, block as usize);
        frame.push(0);
        left -= block;
    }
}

/// Appends to `frame` the header of a block of type `kind` and `length` bytes that is not the last.
fn header(frame: &mut Vec<u8>, kind: u32, length: usize) {
    let header = ((length as u32) << 3) | (kind << 1);
    frame.extend(&header.to_le_bytes()[..3]);
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use ruzstd::decoding::StreamingDecoder;

    use super::*;

    /// Returns the disk that `frame` holds, as the hypervisor reads one.
    fn read(frame: &[u8]) -> std::io::Result<Vec<u8>> {
        let mut decoder = StreamingDecoder::new(frame).map_err(std::io::Error::other)?;
        let mut disk = Vec::new();
        decoder.read_to_end(&mut disk)?;
        Ok(disk)
    }

    /// Returns a disk of `size` bytes with `runs`, and its frame.
    fn written(size: usize, runs: Vec<Run>) -> (Vec<u8>, Vec<u8>) {
        let mut disk = vec![0; size];
        for (at, run) in &runs {
            disk[*at as usize..*at as usize + run.len()].copy_from_slice(run);
        }
        let (mut frame, mut bytes) = Frame::new(size as u64);
        for run in runs {
            bytes.extend(frame.run(run));
        }
        bytes.extend(frame.finish());
        (disk, bytes)
    }

    #[test]
    fn a_frame_holds_the_disk_and_its_zeros_take_no_room() {
        let size = 64 << 20;
        let data: Vec<u8> = (0..300_000_u32).map(|n| (n % 251) as u8).collect();
        let zeros = vec![0; 3 * BLOCK];
        let runs = vec![(0, data.clone()), (5 << 20, zeros), (6 << 20, data)];
        let (disk, frame) = written(size, runs);
        assert_eq!(read(&frame).expect("a frame"), disk);
        assert!(frame.len() < 610_000, "{} bytes", frame.len());
    }

    #[test]
    fn a_frame_cut_short_is_no_disk() {
        let (_, frame) = written(1 << 20, vec![(4096, vec![7; 200_000])]);
        for length in [
            0,
            3,
            13,
            20,
            frame.len() / 2,
            frame.len() - 3,
            frame.len() - 1,
        ] {
            assert!(read(&frame[..length]).is_err(), "{length} bytes");
        }
    }
}
