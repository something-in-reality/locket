//! What the log and the files guarantee.

use std::assert_matches;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Instant;

use object_store::{PutMode, UpdateVersion};
use schema::Retention;

use super::*;

/// A day, and a second, in milliseconds.
const DAY: u64 = 24 * 60 * 60 * 1000 + 1000;

#[tokio::test]
async fn an_event_is_there_once_its_append_returns() {
    on_each(async |place| {
        let mut held = Vec::new();
        for value in 0..4 {
            let open = place.open(1000).await;
            assert_matches!(append(&open.store, &[note("a", [value])]).await, Ok(Ok(_)));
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
async fn an_append_whose_answers_are_lost_is_stored_once_or_closes_the_log() {
    on_each(async |place| {
        let topics = [(NOTES, Retention::Compact)].into();
        let mut open = place.open(1000).await;
        place.faults.lost.store(3, SeqCst);
        for value in 0..12 {
            let key = value.to_string();
            let puts = [note(&key, [100]), note(&key, [value])];
            let first = match append(&open.store, &puts).await {
                Ok(_) => continue,
                Err(Error::Unknown { first, .. }) => first,
                Err(error) => panic!("{error}"),
            };
            place.faults.lost.store(0, SeqCst);
            open = place.open(1000).await;
            // This deletes the event at `first`, if it is there.
            open.store
                .retain(&user(), 1000, &topics)
                .await
                .expect("retained");
            if !open.store.has(first).await.expect("read") {
                assert_matches!(append(&open.store, &puts).await, Ok(Ok(_)));
            }
            place.faults.lost.store(3, SeqCst);
        }
        place.faults.lost.store(0, SeqCst);
        let mut held = values(&open.store).await;
        held.retain(|value| *value != [100]);
        let once: Vec<_> = (0..12).map(|value| [value]).collect();
        assert_eq!(held, once);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_host_whose_clock_is_behind_the_last_ones_writes_on() {
    let mut place = Place::memory(InMemory::new());
    let mut held = Vec::new();
    for value in 0..32 {
        let time = 1_000_000 - 1000 * u64::from(value);
        let open = place.open(time).await;
        assert_eq!(values(&open.store).await, held);
        assert_matches!(append(&open.store, &[note("a", [value])]).await, Ok(Ok(_)));
        held.push([value]);
        // Long enough for the tables to be merged.
        tokio::time::sleep(std::time::Duration::from_secs(60 * 60)).await;
        assert_matches!(append(&open.store, &[]).await, Ok(Ok(_)));
        if value % 3 > 0 {
            open.store.close().await;
        }
        if value % 7 == 6 {
            // The next opening is at the time of the first.
            place.storage.clock = Arc::default();
        }
    }
    let head = Head::read(&place.storage)
        .await
        .expect("read")
        .expect("a head");
    assert_eq!(
        head.log, 4,
        "the log is written anew each time the clock goes back"
    );
}

#[tokio::test]
async fn a_clock_that_was_ahead_dates_and_keeps_no_later_event() {
    let place = Place::memory(InMemory::new());
    let open = place.open(1000).await;
    for (value, time) in [(0, 1000), (1, DAY), (2, 2000), (3, 90_000)] {
        let puts = [note("a", [value])];
        let appended = open.store.append(&user(), time, &NOTES, &puts, None).await;
        assert_matches!(appended, Ok(Ok(_)));
    }
    let times =
        async || Vec::from_iter(records(&open.store).await.iter().map(|record| record.time));
    assert_eq!(times().await, [1000, DAY, 2000, 90_000]);
    let minute = [(NOTES, Retention::Period(60))].into();
    let retained = open.store.retain(&user(), 100_000, &minute).await;
    retained.expect("retained");
    assert_eq!(times().await, [DAY, 90_000]);
}

#[tokio::test]
async fn a_log_that_got_no_event_is_written_anew() {
    on_each(async |place| {
        // Its first batch never arrived.
        let store = Store::open(&place.storage, 0).await.expect("opened");
        store.close().await;
        let copy = crate::store::read(&place.storage, 0).await.expect("read");
        fs::write(place.host.path().join("restore"), copy).expect("written");
        let open = place.open(1000).await;
        assert_matches!(append(&open.store, &[note("a", [0])]).await, Ok(Ok(_)));
        assert_eq!(values(&open.store).await, [[0]]);
    })
    .await;
}

#[tokio::test]
async fn a_log_of_another_locket_is_refused_and_stays() {
    on_each(async |place| {
        let open = place.open(1000).await;
        assert_matches!(append(&open.store, &[note("a", [0])]).await, Ok(Ok(_)));
        let refused = place.open_of(locket(1), 2000).await;
        assert_matches!(refused, Err(Error::Foreigner { locket: other, .. }) if other == locket(0));
        assert_matches!(append(&open.store, &[note("a", [1])]).await, Ok(Ok(_)));
        assert_eq!(values(&open.store).await, [[0], [1]]);
    })
    .await;
}

#[tokio::test]
async fn an_old_log_is_refused_once_the_events_went_on_without_it() {
    on_each(async |place| {
        let open = place.open(1000).await;
        assert_matches!(append(&open.store, &[note("a", [0])]).await, Ok(Ok(_)));
        open.hourly(1000, place.host.path()).await.expect("copied");
        // This one is in no copy.
        assert_matches!(append(&open.store, &[note("a", [1])]).await, Ok(Ok(_)));
        open.store.close().await;

        let (copy, restore) = (
            place.host.path().join("copy"),
            place.host.path().join("restore"),
        );
        // The events go on from the copy, in another storage.
        let elsewhere = Place::memory(InMemory::new());
        fs::copy(&copy, elsewhere.host.path().join("restore")).expect("copied");
        elsewhere.open(2000).await;
        fs::copy(elsewhere.host.path().join("copy"), &copy).expect("copied");

        // An attempt adds nothing to it.
        for time in [3000, 4000] {
            assert_matches!(place.try_open(time).await, Err(Error::Lost { .. }));
        }
        fs::rename(&copy, &restore).expect("renamed");
        assert_eq!(values(&place.open(5000).await.store).await, [[0]]);
    })
    .await;
}

#[tokio::test]
async fn who_opened_the_log_last_alone_writes_to_it() {
    on_each(async |place| {
        let first = place.open(1000).await;
        assert_matches!(append(&first.store, &[note("a", [0])]).await, Ok(Ok(_)));
        let second = place.open(1000).await;
        let refused = append(&first.store, &[note("a", [1])]).await;
        assert_matches!(refused, Err(Error::Unknown { .. }));
        assert_matches!(first.store.closed().await, slatedb::CloseReason::Fenced);
        assert_matches!(append(&second.store, &[note("a", [2])]).await, Ok(Ok(_)));
        assert_eq!(values(&second.store).await, [[0], [2]]);
    })
    .await;
}

#[tokio::test]
async fn a_log_lost_from_the_storage_is_refused_and_made_again_from_its_copy_alone() {
    on_each(async |place| {
        let (copy, restore) = (
            place.host.path().join("copy"),
            place.host.path().join("restore"),
        );
        let open = place.open(1000).await;
        for value in 0..4 {
            assert_matches!(append(&open.store, &[note("a", [value])]).await, Ok(Ok(_)));
        }
        let kept = records(&open.store).await;
        open.hourly(1000, place.host.path()).await.expect("copied");
        // This one is in no copy.
        let lost = append(&open.store, &[note("a", [4]), note("a", [5])]).await;
        let lost = after(lost.expect("appended").expect("no conflict"), 1);
        open.store.close().await;
        place.clear().await;

        assert_matches!(place.try_open(2000).await, Err(Error::Lost { .. }));
        fs::rename(&copy, &restore).expect("renamed");
        let open = place.open(2000).await;
        assert!(!restore.exists() && copy.exists());
        assert_eq!(records(&open.store).await, kept);

        let page = async |after| open.store.page(&NOTES, None, Start::After(after)).await;
        assert_matches!(page(lost).await, Err(Error::Elsewhere(position)) if position == lost);
        let begun = *open.store.stored().borrow();
        assert_matches!(page(begun).await, Ok(page) if page.next == begun);
        let appended = append(&open.store, &[note("a", [6])]).await;
        assert_matches!(appended, Ok(Ok(position)) if position == begun.next());
        assert_matches!(page(lost).await, Err(Error::Elsewhere(_)));
        assert_matches!(page(begun).await, Ok(page) if page.events.len() == 1);
        assert_matches!(page(after(begun, 2)).await, Err(Error::Elsewhere(_)));
    })
    .await;
}

#[tokio::test]
async fn a_copy_replaces_a_log_that_is_there_and_half_a_copy_replaces_none() {
    on_each(async |place| {
        let (copy, restore) = (
            place.host.path().join("copy"),
            place.host.path().join("restore"),
        );
        let open = place.open(1000).await;
        // More than one batch of the restore.
        let large = vec![7; 700 << 10];
        for _ in 0..4 {
            assert_matches!(
                append(&open.store, &[note("a", large.clone())]).await,
                Ok(Ok(_))
            );
        }
        open.hourly(1000, place.host.path()).await.expect("copied");
        assert_matches!(append(&open.store, &[note("a", [1])]).await, Ok(Ok(_)));
        open.store.close().await;

        let whole = fs::read(&copy).expect("a copy");
        for damaged in [&whole[..whole.len() / 2], &whole[1..], &[]] {
            fs::write(&restore, damaged).expect("written");
            assert_matches!(place.try_open(2000).await, Err(Error::Copy(_)));
        }
        fs::remove_file(&restore).expect("removed");
        assert_eq!(values(&place.open(2000).await.store).await.len(), 5);

        fs::write(&restore, &whole).expect("written");
        assert_eq!(values(&place.open(3000).await.store).await, vec![large; 4]);
        let logs = place
            .storage
            .objects
            .list_with_delimiter(Some(&Location::from("log")))
            .await;
        let logs = logs.expect("listed").common_prefixes;
        let held = async |log: &Location| place.storage.list(log).await.expect("listed").len();
        let mut held_by_logs = Vec::new();
        for log in &logs {
            held_by_logs.push(held(log).await);
        }
        held_by_logs.retain(|held| *held > 0);
        assert_eq!(
            held_by_logs.len(),
            1,
            "the log that the copy replaced is deleted"
        );
    })
    .await;
}

#[tokio::test]
async fn a_page_ends_at_256_events_or_a_mebibyte_and_the_next_begins_after_it() {
    on_each(async |place| {
        let store = place.open(1000).await.store;
        let small = append(&store, &vec![note("small", [0]); 256]).await;
        let small = small.expect("appended").expect("no conflict");
        let large = append(&store, &vec![note("large", vec![0; 400 << 10]); 4]).await;
        let large = large.expect("appended").expect("no conflict");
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
        let store = place.open(1000).await.store;
        let removal = Put {
            value: None,
            ..note("b", [])
        };
        let puts = [note("a", [1]), note("b", [2]), note("a", [3]), removal];
        assert_matches!(append(&store, &puts).await, Ok(Ok(_)));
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
async fn a_file_is_kept_while_an_event_names_it_and_for_a_day_after() {
    on_each(async |place| {
        let open = place.open(1000).await;
        let keep = async |bytes: &'static [u8]| {
            let staged = open.files.stage(contents(bytes)).await.expect("staged");
            open.files.keep(staged).await.expect("kept")
        };
        let read = async |file| match open.files.read(file, 0).await.expect("read") {
            Some(contents) => Some(collected(contents).await.expect("whole")),
            None => None,
        };
        let sweep = async |time| open.files.sweep(time, &open.store).await.expect("swept");
        let (named, unnamed) = (keep(b"named").await, keep(b"unnamed").await);
        assert_eq!(keep(b"named").await, named);
        let put = Put {
            file: Some(named),
            ..note("a", [0])
        };
        assert_matches!(append(&open.store, &[put]).await, Ok(Ok(_)));
        sweep(1000).await;
        sweep(2000).await;
        assert_eq!(read(unnamed).await.as_deref(), Some(&b"unnamed"[..]));
        sweep(1000 + DAY).await;
        assert_eq!(read(unnamed).await, None);
        assert_eq!(read(named).await.as_deref(), Some(&b"named"[..]));
    })
    .await;
}

#[tokio::test]
async fn a_file_is_read_from_any_byte_on() {
    on_each(async |place| {
        let open = place.open(1000).await;
        let staged = open.files.stage(contents("whole")).await.expect("staged");
        let file = open.files.keep(staged).await.expect("kept");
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
        let open = place.open(1000).await;
        // More than one request takes.
        let mebibytes = (0..12).map(|number| Ok(Bytes::from(vec![number; 1 << 20])));
        let staged = open.files.stage(futures::stream::iter(mebibytes).boxed());
        let file = open.files.keep(staged.await.expect("staged")).await;
        let file = file.expect("kept");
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
        let open = place.open(1000).await;
        let cut = || schema::Error::Retry("the writer ended".to_owned());
        // One that fits into a request, and one of which a part is written.
        for mebibytes in [1, 11] {
            let part = (0..mebibytes).map(|_| Ok(Bytes::from_static(&[7; 1 << 20])));
            let part = futures::stream::iter(part.chain([Err(cut())]));
            assert_matches!(
                open.files.stage(part.boxed()).await,
                Err(Error::Incomplete(_))
            );
        }
        let left = open.files.stage(contents("left")).await.expect("staged");
        drop(left);
        // The next process deletes what this one staged.
        let open = place.open(2000).await;
        open.files.sweep(2000, &open.store).await.expect("swept");
        let files = place.storage.list(&Location::from("files")).await;
        assert_eq!(files.expect("listed"), []);

        let staged = open.files.stage(contents("whole")).await.expect("staged");
        let file = open.files.keep(staged).await.expect("kept");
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

#[tokio::test]
async fn a_file_that_comes_again_and_again_is_kept() {
    on_each(async |place| {
        let open = place.open(1000).await;
        for _ in 0..20 {
            let staged = open.files.stage(contents("again")).await.expect("staged");
            open.files.keep(staged).await.expect("kept");
        }
        // A bucket takes about one write a second to one name.
        let written = place.faults.asked.lock()["copy files"];
        assert_eq!(written, 1);
        let files = place.storage.list(&Location::from("files")).await;
        assert_eq!(files.expect("listed").len(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_name_is_taken_once_and_replaced_as_it_was_read() {
    on_each(async |place| {
        let objects = &place.storage.objects;
        let at = Location::from("name");
        let put = async |bytes: &'static str, mode: PutMode| {
            objects.put_opts(&at, bytes.into(), mode.into()).await
        };
        // Each write is made twice, as one is whose answer is lost.
        put("first", PutMode::Create).await.expect("taken");
        assert_matches!(
            put("first", PutMode::Create).await,
            Err(object_store::Error::AlreadyExists { .. })
        );
        if !place.storage.is_conditional() {
            return;
        }
        let read = objects.get(&at).await.expect("read").meta;
        let version = PutMode::Update(UpdateVersion {
            e_tag: read.e_tag,
            version: read.version,
        });
        put("second", version.clone()).await.expect("replaced");
        assert_matches!(
            put("second", version).await,
            Err(object_store::Error::Precondition { .. })
        );
        let read = place.storage.read(&at).await.expect("read");
        assert_eq!(read, Some("second".into()));
    })
    .await;
}

#[tokio::test]
async fn a_listing_has_every_object() {
    on_each(async |place| {
        // A bucket lists 1,000 at a time.
        let names = (0..1100).map(|number| Location::from(format!("many/{number}")));
        let names = BTreeSet::from_iter(names);
        let put = async |at| {
            let put = place.storage.objects.put(at, "".into()).await;
            put.expect("put");
        };
        let puts = futures::stream::iter(&names);
        puts.for_each_concurrent(AT_ONCE, put).await;
        let listed = place.storage.list(&Location::from("many")).await;
        assert_eq!(BTreeSet::from_iter(listed.expect("listed")), names);
    })
    .await;
}

#[tokio::test]
#[ignore = "it times the storage"]
async fn an_append_and_an_opening_take_so_long() {
    on_each(async |place| {
        let opened = async |time| {
            let began = Instant::now();
            let open = place.open(time).await;
            eprintln!("opened after {:?}", began.elapsed());
            open
        };
        let open = opened(1000).await;
        let mut times = Vec::new();
        for value in 0..50 {
            let began = Instant::now();
            assert_matches!(append(&open.store, &[note("a", [value])]).await, Ok(Ok(_)));
            times.push(began.elapsed());
        }
        times.sort();
        eprintln!("appended after {:?}, at most {:?}", times[25], times[49]);
        // One that finds the log as a power cut leaves it, and one that finds it closed.
        drop(open);
        let open = opened(2000).await;
        let began = Instant::now();
        open.store.close().await;
        eprintln!("closed after {:?}", began.elapsed());
        drop(opened(3000).await);
    })
    .await;
}

#[tokio::test]
#[ignore = "it writes a gigabyte"]
async fn a_gigabyte_takes_so_long() {
    on_each(async |place| {
        let open = place.open(1000).await;
        let mebibytes = (0..1024).map(|_| Ok(Bytes::from_static(&[7; 1 << 20])));
        let began = Instant::now();
        let staged = open.files.stage(futures::stream::iter(mebibytes).boxed());
        let staged = staged.await.expect("staged");
        eprintln!("written after {:?}", began.elapsed());
        let file = open.files.keep(staged).await.expect("kept");
        eprintln!("named after {:?}", began.elapsed());
        let mut read = open
            .files
            .read(file, 0)
            .await
            .expect("read")
            .expect("there");
        while let Some(chunk) = read.next().await {
            chunk.expect("whole");
        }
        eprintln!("read after {:?}", began.elapsed());
    })
    .await;
}

/// The store that the release before this one of SlateDB wrote, or an earlier one of the three that
/// this one reads. To raise the version, write it anew with the present one first:
/// `cargo test -p database -- --ignored a_store_of_this_version_is_written`.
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
    let open = place.open(5000).await;
    let held: Vec<_> = (0..8).map(|value| [value]).collect();
    assert_eq!(values(&open.store).await, held);
    assert_matches!(append(&open.store, &[note("a", [8])]).await, Ok(Ok(_)));
    open.store.close().await;
    assert_eq!(values(&place.open(6000).await.store).await.len(), 9);
}

#[tokio::test]
#[ignore = "it writes the store of the test before this one"]
async fn a_store_of_this_version_is_written() {
    let place = Place::folder();
    // Half of the events are in the tables, and half in the write-ahead log.
    for value in 0..8 {
        let open = place.open(1000).await;
        assert_matches!(append(&open.store, &[note("a", [value])]).await, Ok(Ok(_)));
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
