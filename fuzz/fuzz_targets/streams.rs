//! Reads arbitrary bytes as what a peer sends on a connection, chosen by the first byte: the
//! start of a message's stream, as its head; a stream that a message carries, as its name and its
//! chunks; or a sequence of messages opened, streams arriving and heads read, as the table of a
//! connection's streams keeps them. A head or a stream read is read again from its own bytes, and
//! the table keeps no stream of a message whose head was read, passes each stream to at most the
//! one receiver of its name, and keeps a slot of the window for each stream expected, whatever
//! the count of streams a head declares.

#![no_main]

use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt as _, stream};
use libfuzzer_sys::fuzz_target;
use net::fuzz::{SLOT, Table, head, stream, written};
use schema::wire::StreamName;

/// Reads `bytes` as the start of a message's stream, and a head read from them again from its
/// own frame.
fn heads(bytes: &[u8]) {
    let Some((read, frame, declared)) = head(bytes) else {
        return;
    };
    let length = u32::from_be_bytes(bytes[..4].try_into().expect("a frame's length is 4 bytes"));
    assert_eq!(
        frame, length as usize,
        "a head keeps its frame's bytes of the window"
    );
    assert_eq!(
        declared,
        read.streams as usize * SLOT,
        "a head keeps a slot of the window for each stream it declares"
    );
    let framed = futures::executor::block_on(net::framed(stream::iter([read.clone()])).next());
    let framed = framed
        .expect("a head is framed")
        .expect("a head fits a frame");
    assert_eq!(
        head(&framed).map(|(again, ..)| again),
        Some(read),
        "a head is read from its frame"
    );
}

/// Reads `bytes` as a stream that a message carries, and a stream read from them again from the
/// bytes its writer writes.
fn streams(bytes: &[u8]) {
    let Some((name, chunks)) = stream(bytes) else {
        return;
    };
    let ended = chunks.iter().position(Result::is_err);
    assert!(
        ended.is_none_or(|ended| ended + 1 == chunks.len()),
        "a stream ends at its first error"
    );
    assert!(
        chunks.iter().flatten().all(|chunk| !chunk.is_empty()),
        "no chunk is empty"
    );
    let again = stream(&written(name.clone(), chunks.clone()));
    assert_eq!(
        again,
        Some((name, chunks)),
        "a stream is read from its writer's bytes"
    );
}

/// Runs the table of a connection's streams over the operations of `bytes`, three bytes each.
fn table(bytes: &[u8]) {
    let mut table = Table::default();
    let mut sides = BTreeSet::new();
    let mut opened = Vec::new();
    let mut read = BTreeSet::new();
    let mut names = BTreeMap::new();
    let mut receivers = Vec::new();
    for (number, operation) in (0..).zip(bytes.chunks_exact(3)) {
        let &[choice, a, b] = operation else {
            unreachable!("each operation is three bytes");
        };
        match choice % 3 {
            0 => {
                let client = choice & 4 == 0;
                if sides.insert((client, a)) {
                    opened.push(table.open(client, u64::from(a)));
                }
            }
            1 => {
                let message = opened
                    .get(usize::from(a) % opened.len().max(1))
                    .copied()
                    .unwrap_or(u64::from(a));
                let name = StreamName {
                    message,
                    index: u32::from(b % 8),
                };
                names.insert(number, name.clone());
                table.arrive(name, number);
            }
            _ => {
                let Some(&message) = opened.get(usize::from(a) % opened.len().max(1)) else {
                    continue;
                };
                if !read.insert(message) {
                    continue;
                }
                let count = u32::from(b) << (choice / 3 % 32);
                let pipes = table.read(message, count).unwrap_or_default();
                receivers.extend(
                    (0..count)
                        .zip(pipes)
                        .map(|(index, pipe)| (message, index, pipe)),
                );
            }
        }
        for &message in &read {
            assert!(!table.keeps(message), "no stream of a message read is kept");
        }
        let (declared, acquired) = table.window();
        assert_eq!(
            declared, acquired,
            "the window holds a slot for each stream expected, and no more"
        );
    }
    let mut received = BTreeSet::new();
    for (message, index, mut receiver) in receivers {
        let Ok(number) = receiver.try_recv() else {
            continue;
        };
        assert_eq!(
            names.get(&number),
            Some(&StreamName { message, index }),
            "a stream is passed to the receiver of its name"
        );
        assert!(
            received.insert(number),
            "a stream is passed to one receiver"
        );
    }
}

fuzz_target!(|bytes: &[u8]| {
    let Some((&choice, bytes)) = bytes.split_first() else {
        return;
    };
    match choice % 3 {
        0 => heads(bytes),
        1 => streams(bytes),
        _ => table(bytes),
    }
});
