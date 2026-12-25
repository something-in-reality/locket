//! What the log and the files guarantee.

use std::assert_matches;
use std::path::Path;
use std::sync::atomic::Ordering::SeqCst;

use schema::Retention;

use super::*;
use crate::store::WEEK;

#[tokio::test]
async fn an_event_is_there_once_its_append_returns() {
    on_each(async |place| {
        let mut held = Vec::new();
        for value in 0..4 {
            let open = place.open().await;
            assert_matches!(append(&open.store, &[note("a", [value])]).await, Ok(_));
            held.push([value]);
            assert_eq!(values(&open.store).await, held);
            // Each second time the process ends without a word.
            if value % 2 == 0 {
                open.store.close().await;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn an_append_whose_answers_are_lost_is_stored_once() {
    on_each(async |place| {
        let topics = [(NOTES, Retention::Period(0))].into();
        let mut open = place.open().await;
        for value in 0..12 {
            let key = value.to_string();
            let puts = [note(&key, [100]), note(&key, [value])];
            let id = database::Id(1000, value.into());
            place.faults.lost.store(3, SeqCst);
            while append_as(id, &open.store, &puts).await.is_err() {
                place.faults.lost.store(0, SeqCst);
                open = place.open().await;
                // This deletes the first of the two events, if it is there.
                let retained = open.store.retain(1000, &topics).await;
                retained.expect("retained");
            }
        }
        place.faults.lost.store(0, SeqCst);
        let mut held = values(&open.store).await;
        held.retain(|value| *value != [100]);
        let once: Vec<_> = (0..12).map(|value| [value]).collect();
        assert_eq!(held, once);
    })
    .await;
}

#[tokio::test]
async fn two_lockets_in_one_storage_have_each_a_log_and_files_of_their_own() {
    on_each(async |place| {
        let opened = [place.open().await, place.open_of(locket(1)).await];
        let mut files = Vec::new();
        for (open, value) in opened.iter().zip([0, 1]) {
            let file = open
                .files
                .store(contents(vec![value]), drawn(1000), &open.store);
            let file = file.await.expect("stored");
            let put = Put {
                file: Some(file),
                ..note("a", [value])
            };
            assert_matches!(append(&open.store, &[put]).await, Ok(_));
            files.push(file);
        }
        for ((open, value), file) in opened.iter().zip([0, 1]).zip(files) {
            open.files.sweep(1000, &open.store).await.expect("swept");
            assert_eq!(values(&open.store).await, [[value]]);
            let read = open.files.read(file, 0).await.expect("read");
            let read = collected(read.expect("there")).await;
            assert_eq!(read.expect("whole"), [value]);
        }
    })
    .await;
}

#[tokio::test]
async fn a_sweep_deletes_the_files_that_no_event_names_and_nothing_that_it_does_not_know() {
    on_each(async |place| {
        let open = place.open().await;
        let file = open
            .files
            .store(contents(vec![0]), drawn(1000), &open.store);
        let file = file.await.expect("stored");
        let there = async || place.storage.list(&Location::from("files")).await;
        let [stored] = &there().await.expect("listed")[..] else {
            panic!("one file");
        };
        let later = Location::from(format!("{stored}.later"));
        let objects = &place.storage.objects;
        objects.put(&later, vec![1].into()).await.expect("put");
        let swept = open.files.sweep(1001 + WEEK, &open.store).await;
        swept.expect("swept");
        assert_eq!(there().await.expect("listed"), [later]);
        let gone = open.files.read(file, 0).await.expect("read");
        assert!(gone.is_none());
    })
    .await;
}

#[tokio::test]
async fn who_opened_the_log_last_alone_writes_to_it() {
    on_each(async |place| {
        let first = place.open().await;
        assert_matches!(append(&first.store, &[note("a", [0])]).await, Ok(_));
        let second = place.open().await;
        let refused = append(&first.store, &[note("a", [1])]).await;
        assert_matches!(refused, Err(Error::Taken));
        assert_matches!(first.store.closed().await, Error::Taken);
        assert_matches!(append(&second.store, &[note("a", [2])]).await, Ok(_));
        assert_eq!(values(&second.store).await, [[0], [2]]);
    })
    .await;
}

#[tokio::test]
async fn a_page_ends_at_256_events_or_a_mebibyte_and_the_next_begins_after_it() {
    on_each(async |place| {
        let store = place.open().await.store;
        let small = append(&store, &vec![note("small", [0]); 256]).await;
        let small = small.expect("appended");
        let large = append(&store, &vec![note("large", vec![0; 400 << 10]); 4]).await;
        let large = large.expect("appended");
        let mut start = Start::All;
        let mut pages = Vec::new();
        loop {
            let page = store.page(&NOTES, None, start).await.expect("a page");
            pages.push((page.events[0].position, page.events.len(), page.last));
            if page.last {
                assert_eq!(page.next, *store.stored().borrow());
                break;
            }
            start = Start::After(page.next);
        }
        let fourth = after(large, 3);
        let held = [(small, 256, false), (large, 3, false), (fourth, 1, true)];
        assert_eq!(pages, held);
    })
    .await;
}

#[tokio::test]
async fn a_page_of_the_newest_holds_each_keys_value_and_no_removal() {
    on_each(async |place| {
        let store = place.open().await.store;
        let removal = Put {
            value: None,
            ..note("b", [])
        };
        let puts = [note("a", [1]), note("b", [2]), note("a", [3]), removal];
        assert_matches!(append(&store, &puts).await, Ok(_));
        let newest = async |key| {
            let page = store
                .page(&NOTES, key, Start::Newest)
                .await
                .expect("a page");
            let events = page.events.into_iter();
            events.map(|event| event.value).collect::<Vec<_>>()
        };
        assert_eq!(newest(None).await, [Some(vec![3])]);
        assert_eq!(newest(Some("b")).await, []);
    })
    .await;
}

#[tokio::test]
async fn a_file_is_read_from_any_byte_on() {
    on_each(async |place| {
        let open = place.open().await;
        let file = open
            .files
            .store(contents("whole"), drawn(1000), &open.store)
            .await;
        let file = file.expect("stored");
        for start in 0..=5 {
            let read = open
                .files
                .read(file, start)
                .await
                .expect("read")
                .expect("there");
            let left = &b"whole"[usize::try_from(start).expect("small")..];
            assert_eq!(collected(read).await.expect("whole"), left);
        }
        assert_matches!(
            open.files.read(file, 6).await.err(),
            Some(Error::Past { .. })
        );
    })
    .await;
}

#[tokio::test]
async fn a_file_that_is_written_in_parts_is_whole() {
    on_each(async |place| {
        let open = place.open().await;
        // More than one request takes.
        let mebibytes = (0..12).map(|number| Ok(Bytes::from(vec![number; 1 << 20])));
        let mebibytes = futures::stream::iter(mebibytes).boxed();
        let file = open
            .files
            .store(mebibytes, drawn(1000), &open.store)
            .await
            .expect("stored");
        assert_eq!(file.size, 12 << 20);
        let read = open.files.read(file, 0).await.expect("read");
        let read = collected(read.expect("there")).await.expect("whole");
        assert_eq!(read.len(), 12 << 20);
    })
    .await;
}

#[tokio::test]
async fn a_file_that_is_not_whole_is_refused_and_leaves_nothing() {
    on_each(async |place| {
        let open = place.open().await;
        let cut = || schema::Error::Retry("the writer ended".to_owned());
        // One that fits into a request, and one of which a part is written.
        for mebibytes in [1, 11] {
            let part = (0..mebibytes).map(|_| Ok(Bytes::from_static(&[7; 1 << 20])));
            let part = futures::stream::iter(part.chain([Err(cut())]));
            assert_matches!(
                open.files
                    .store(part.boxed(), drawn(1000), &open.store)
                    .await,
                Err(Error::Incomplete(_))
            );
        }
        let files = place.storage.list(&Location::from("files")).await;
        assert_eq!(files.expect("listed"), []);

        let file = open
            .files
            .store(contents("whole"), drawn(1000), &open.store)
            .await;
        let file = file.expect("stored");
        let files = place.storage.list(&Location::from("files")).await;
        let at = &files.expect("listed")[0];
        place
            .storage
            .objects
            .put(at, "wrong".into())
            .await
            .expect("put");
        let read = open
            .files
            .read(file, 0)
            .await
            .expect("read")
            .expect("there");
        assert_matches!(collected(read).await, Err(schema::Error::Reject(_)));
    })
    .await;
}

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/store");

fn copied(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("a directory");
    for entry in fs::read_dir(from).expect("a directory") {
        let path = entry.expect("an entry").path();
        let to = to.join(path.file_name().expect("a name"));
        match path.is_dir() {
            true => copied(&path, &to),
            false => drop(fs::copy(&path, to).expect("copied")),
        }
    }
}

#[tokio::test]
async fn a_store_of_the_version_before_opens() {
    let place = Place::folder();
    let folder = place.folder.as_ref().expect("a folder").path();
    copied(Path::new(FIXTURE), folder);
    let open = place.open().await;
    let held: Vec<_> = (0..8).map(|value| [value]).collect();
    assert_eq!(values(&open.store).await, held);
    assert_matches!(append(&open.store, &[note("a", [8])]).await, Ok(_));
    open.store.close().await;
    assert_eq!(values(&place.open().await.store).await.len(), 9);
}

#[tokio::test]
#[ignore = "it writes the store of the test before this one"]
async fn a_store_of_this_version_is_written() {
    let place = Place::folder();
    // Half of the events are in the tables, and half in the write-ahead log.
    for value in 0..8 {
        let open = place.open().await;
        assert_matches!(append(&open.store, &[note("a", [value])]).await, Ok(_));
        if value < 4 {
            open.store.close().await;
        }
    }
    let _ = fs::remove_dir_all(FIXTURE);
    copied(
        place.folder.as_ref().expect("a folder").path(),
        Path::new(FIXTURE),
    );
}
