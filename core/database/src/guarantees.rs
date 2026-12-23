//! What the database's directory guarantees, whatever store is in it: each test reaches it through
//! [`Open`], and its files as a whole alone.
//!
//! [`cut`] sees the writes and syncs of [`crate::disk`] alone, so for a store that writes its files in
//! another way, the tests of a power cut, a failed sync and a full disk prove nothing.

mod model;

use std::assert_matches;
use std::fs;
use std::path::Path;

use schema::TopicName;
use schema::database::{Position, Put, Start};
use schema::test::alice;

use super::Open;
use crate::disk::cut;
use crate::error::Error;
use crate::store::{Appended, Store};

pub(crate) const NOTES: TopicName = TopicName::from_static("test.notes.v1");

/// Returns a put of `value` as the newest value of `key`.
pub(crate) fn note(key: &str, value: impl Into<Vec<u8>>) -> Put {
    Put {
        key: Some(key.to_owned()),
        value: Some(value.into()),
        file: None,
        expected: None,
    }
}

/// Appends `puts` to [`NOTES`] at time 1000.
pub(crate) fn append(store: &Store, puts: Vec<Put>) -> Result<Appended, Error> {
    store.append(alice(), 1000, &NOTES, puts, None)
}

/// Returns each value that `store` holds of [`NOTES`], in order.
pub(crate) fn values(store: &Store) -> Vec<Vec<u8>> {
    let (mut values, mut start) = (Vec::new(), Start::All);
    loop {
        let page = store.page(&NOTES, None, start).expect("a page");
        values.extend(page.events.into_iter().filter_map(|event| event.value));
        if page.last {
            return values;
        }
        start = Start::After(page.next);
    }
}

fn open(directory: &Path) -> Open {
    Open::new(directory, 1000).expect("the directory opens")
}

/// Returns a directory with the notes 0 to 3, one append each.
fn noted() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("a directory");
    let open = open(directory.path());
    for value in 0..4 {
        assert_matches!(append(&open.store, vec![note("a", [value])]), Ok(Ok(_)));
    }
    directory
}

/// Copies what is in `from`, which is closed, to a new directory.
fn copied(from: &Path) -> tempfile::TempDir {
    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("a directory");
        for entry in fs::read_dir(from).expect("a directory") {
            let path = entry.expect("an entry").path();
            let to = to.join(path.file_name().expect("a name"));
            if path.is_dir() {
                copy(&path, &to);
            } else {
                fs::copy(&path, to).expect("copied");
            }
        }
    }
    let to = tempfile::tempdir().expect("a directory");
    copy(from, to.path());
    to
}

#[test]
fn a_directory_is_open_once_at_a_time() {
    let directory = noted();
    let first = open(directory.path());
    assert_matches!(Open::new(directory.path(), 1000), Err(Error::Lock(_)));
    drop(first);
    open(directory.path());
}

#[test]
fn an_event_whose_sync_failed_is_on_the_disk_once_another_is_appended_after_a_restart() {
    cut::record();
    // A disk that is full as the directory is opened refuses to write the event again.
    for full in [false, true] {
        let directory = noted();
        let first = open(directory.path());
        cut::fail(0);
        assert_matches!(
            append(&first.store, vec![note("a", [4])]),
            Err(Error::Io(_))
        );
        drop(first);
        assert_matches!(Open::new(directory.path(), 1000), Err(Error::Io(_)));
        cut::succeed();
        cut::full(full);
        let second = open(directory.path());
        cut::full(false);
        assert_matches!(append(&second.store, vec![note("a", [5])]), Ok(Ok(_)));
        let left = tempfile::tempdir().expect("a directory");
        cut::power(directory.path(), left.path());
        let left = open(left.path());
        let held = [[0], [1], [2], [3], [4], [5]];
        assert_eq!(values(&left.store), held, "{full}");
    }
}

#[test]
fn a_full_disk_refuses_an_append_and_the_next_is_taken_once_there_is_room() {
    let directory = noted();
    let first = open(directory.path());
    cut::full(true);
    assert_matches!(
        append(&first.store, vec![note("a", [4])]),
        Err(Error::Io(_))
    );
    assert_eq!(values(&first.store), [[0], [1], [2], [3]]);
    drop(first);
    let second = open(directory.path());
    assert_matches!(
        append(&second.store, vec![note("a", [4])]),
        Err(Error::Io(_))
    );
    cut::full(false);
    assert_matches!(append(&second.store, vec![note("a", [5])]), Ok(Ok(_)));
    drop(second);
    let third = open(directory.path());
    assert_eq!(values(&third.store), [[0], [1], [2], [3], [5]]);
}

#[test]
fn a_position_of_the_database_that_an_older_copy_is_of_is_not_the_copys() {
    let directory = noted();
    let copy = copied(directory.path());
    let original = open(directory.path());
    let lost = append(&original.store, vec![note("a", [4]), note("a", [5])]);
    let lost = lost.expect("appended").expect("no conflict").next();
    let copy = Open::new(copy.path(), 2000).expect("the copy opens").store;
    let after = |position: Position| copy.page(&NOTES, None, Start::After(position));
    assert_matches!(after(lost), Err(Error::Elsewhere(position)) if position == lost);
    let begun = *copy.stored().borrow();
    assert_matches!(after(begun), Ok(page) if page.next == begun);
    let appended = append(&copy, vec![note("a", [6])]);
    assert_matches!(appended, Ok(Ok(position)) if position == begun.next());
    assert_matches!(after(lost), Err(Error::Elsewhere(_)));
    assert_matches!(after(begun), Ok(page) if page.events.len() == 1);
    assert_matches!(after(begun.next().next()), Err(Error::Elsewhere(_)));
    assert_eq!(values(&copy), [[0], [1], [2], [3], [6]]);
}

#[test]
fn a_page_ends_at_256_events_or_a_mebibyte_and_the_next_begins_after_it() {
    let directory = tempfile::tempdir().expect("a directory");
    let store = open(directory.path()).store;
    let small = append(&store, (0..256).map(|_| note("small", [0])).collect());
    let small = small.expect("appended").expect("no conflict");
    let large = vec![0; 400 << 10];
    let large = append(&store, vec![note("large", large); 4]);
    let large = large.expect("appended").expect("no conflict");
    let mut start = Start::All;
    let mut pages = Vec::new();
    loop {
        let page = store.page(&NOTES, None, start).expect("a page");
        pages.push((page.events[0].position, page.events.len(), page.last));
        if page.last {
            assert_eq!(page.next, *store.stored().borrow());
            break;
        }
        start = Start::After(page.next);
    }
    let fourth = Position::from(u64::from(large) + 3);
    assert_eq!(
        pages,
        [(small, 256, false), (large, 3, false), (fourth, 1, true)]
    );
}

#[test]
fn a_page_of_the_newest_holds_each_keys_value_and_no_removal() {
    let directory = tempfile::tempdir().expect("a directory");
    let store = open(directory.path()).store;
    let removal = Put {
        value: None,
        ..note("b", [])
    };
    let puts = vec![note("a", [1]), note("b", [2]), note("a", [3]), removal];
    assert_matches!(append(&store, puts), Ok(Ok(_)));
    let newest = |key| {
        let page = store.page(&NOTES, key, Start::Newest).expect("a page");
        let events = page.events.into_iter();
        events.map(|event| event.value).collect::<Vec<_>>()
    };
    assert_eq!(newest(None), [Some(vec![3])]);
    assert_eq!(newest(Some("b")), []);
}
