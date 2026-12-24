//! The locket's bucket: whom it admits, that a locket changes none that it did not make, that the log leaves one
//! whole, and that a command goes on where the log in it begins again.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{Value, json};
use simulation::vendors::google_cloud::StandIn;

use crate::days::live;
use crate::files::{CLOUD, Files, LAPTOP, VM};
use crate::guarantees::{Broken, in_the_end, the_first_two};
use crate::life::{LONG, Life};
use crate::nix::BUCKET;
use crate::stories::{deploys, must};

/// The time in which a controller looks for what drifted.
const LOOKS: Duration = Duration::from_secs(16 * 60);

/// Everything that a project has of buckets, pools and what is in them.
fn stored(google: &StandIn) -> Value {
    let folders = google.folders.iter();
    let folders = folders.map(|((bucket, folder), policy)| json!([bucket, folder, policy]));
    let providers = google.providers.iter();
    let providers = providers.map(|((pool, id), provider)| json!([pool, id, provider]));
    let objects = google.objects.keys();
    let objects = objects.map(|(bucket, name)| json!([bucket, name]));
    json!({
        "buckets": google.buckets,
        "pools": google.pools,
        "folders": folders.collect::<Vec<_>>(),
        "providers": providers.collect::<Vec<_>>(),
        "objects": objects.collect::<Vec<_>>(),
    })
}

async fn name(life: &Life, bucket: &str) {
    let edit = |files: &mut Files| files.storage = format!("gs://{bucket}");
    life.world.edit(edit).await;
}

/// Checks that a deploy is refused and says `why`, and leaves what Google has as it is.
async fn refused(life: &Life, losing: &[&str], why: &str) -> Result<(), Broken> {
    let google = &life.world.stand_ins().google_cloud;
    let before = stored(&google.lock());
    let ran = life.world.command.deploy_losing(LAPTOP, losing).await;
    let said = ran.code != 0 && (ran.out.contains(why) || ran.err.contains(why));
    must(said, "a_locket_takes_no_bucket_of_somebody_elses", ran)?;
    life.pass(LOOKS).await;
    let after = stored(&google.lock());
    let same = after == before;
    must(
        same,
        "a_locket_takes_no_bucket_of_somebody_elses",
        (before, after),
    )
}

#[test]
fn a_locket_keeps_to_the_bucket_that_it_made() {
    live(Files::default(), async |life| {
        let guarantee = "a_locket_keeps_to_the_bucket_that_it_made";
        let google = &life.world.stand_ins().google_cloud;
        life.world.deploy_first();
        deploys(life, 0).await?;
        let made = google.lock().buckets[BUCKET].clone();
        let right = made["location"] == "US-CENTRAL1" && made["storageClass"] == "STANDARD";
        must(right, guarantee, &made)?;

        // What somebody sets by hand is set back.
        google.lock().buckets.get_mut(BUCKET).expect("it is made")["storageClass"] =
            json!("NEARLINE");
        life.pass(LOOKS).await;
        let now = google.lock().buckets[BUCKET].clone();
        must(now == made, guarantee, &now)?;

        // A bucket with the name of the new one is another locket's, or another project's.
        let object = ("theirs".to_owned(), "backup/cloud/config".to_owned());
        {
            let mut google = google.lock();
            let theirs = json!({
                "name": "theirs",
                "location": "US-CENTRAL1",
                "storageClass": "NEARLINE",
                "labels": { "locket": "another" },
            });
            google.buckets.insert("theirs".to_owned(), theirs);
            google.objects.insert(object, b"a backup".to_vec());
            google.taken.insert("taken".to_owned());
            let log = (BUCKET.to_owned(), "log/1".to_owned());
            google.objects.insert(log, b"an event".to_vec());
        }
        name(life, "theirs").await;
        let diff = life.world.command.diff(LAPTOP).await;
        let old = format!("bucket {BUCKET}");
        let option = format!("--losing \"{old}\"");
        let words = [
            option.as_str(),
            "owner this locket -> nobody (delete it to end its cost and the hosts' access to it)",
            "the locket's use of what is in it",
        ];
        let loses = words.iter().all(|words| diff.out.contains(words));
        must(loses && diff.code == 1, guarantee, &diff)?;
        refused(life, &[], &format!("`{old}`")).await?;
        refused(life, &[&old], "it exists, and is not this locket's").await?;
        name(life, "taken").await;
        refused(
            life,
            &[&old],
            "the bucket name `taken` is another project's",
        )
        .await?;

        // A new bucket is made, and the old one stays with all that is in it, as nobody's.
        name(life, "another").await;
        let ran = life.world.command.deploy_losing(LAPTOP, &[&old]).await;
        let changed = format!("Changed google-cloud acme: {old}");
        let log = life.world.command.log(LAPTOP).await;
        let told = ran.code == 0 && log.out.contains(&changed);
        must(told, guarantee, (ran, log))?;
        let (left, kept) = {
            let google = google.lock();
            let mut kept = google.objects.keys();
            let kept = kept.any(|(bucket, _)| bucket == BUCKET);
            (google.buckets[BUCKET].clone(), kept)
        };
        let mut nobodys = made;
        nobodys["labels"] = json!({});
        must(kept && left == nobodys, guarantee, left)?;
        let made = google.lock().buckets.contains_key("another");
        must(made, guarantee, "no new bucket")?;
        let own = format!("another/backup/{CLOUD}/");
        let admitted = life.world.folders_of(CLOUD);
        must(admitted.contains(&own), guarantee, admitted)?;
        let before = stored(&google.lock());
        life.pass(LOOKS).await;
        let after = stored(&google.lock());
        must(before == after, guarantee, (before, after))
    });
}

#[test]
fn a_locket_takes_no_pool_of_somebody_elses() {
    live(Files::default(), async |life| {
        let pool =
            json!({ "description": "by hand", "state": "ACTIVE", "name": "pools/locket-example" });
        let google = &life.world.stand_ins().google_cloud;
        google
            .lock()
            .pools
            .insert("locket-example".to_owned(), pool);
        life.world.deploy_first();
        let ran = life.world.command.deploy_losing(LAPTOP, &[]).await;
        let guarantee = "a_locket_takes_no_pool_of_somebody_elses";
        must(ran.code != 0, guarantee, ran)?;
        // Nobody reaches the bucket, so the log says nothing: the provider itself does.
        let edit = |files: &mut Files| files.host(VM).revision += 1;
        life.world.edit(edit).await;
        let shown = life.world.command.diff(LAPTOP).await;
        let why = ["pool locket-example", "it exists, and is not this locket's"];
        let said = why.iter().all(|why| shown.out.contains(why));
        must(said, guarantee, shown)?;
        let google = google.lock();
        let kept = google.providers.is_empty() && google.folders.is_empty();
        must(kept && google.pools.len() == 1, guarantee, stored(&google))
    });
}

#[test]
fn a_command_goes_on_where_the_log_is_an_older_one() {
    live(Files::default(), async |life| {
        let guarantee = "a_command_goes_on_where_the_log_is_an_older_one";
        let revise = async || {
            let edit = |files: &mut Files| files.host(VM).revision += 1;
            life.world.edit(edit).await;
        };
        life.world.deploy_first();
        deploys(life, 0).await?;
        life.pass(LONG).await;
        life.back_up();
        let followed = life.world.command.follow(LAPTOP);
        revise().await;
        deploys(life, 0).await?;

        revise().await;
        let ended = life.deploy(LAPTOP, Duration::from_secs(2)).await;
        let restored = life.restore().await;
        must(ended.is_none() && restored, guarantee, (ended, restored))?;
        let ended = life.ended(LAPTOP, LONG).await;
        let right = ended.as_ref().is_some_and(|ended| ended.code == 0);
        must(right, guarantee, &ended)?;

        life.pass(LONG).await;
        let (told, log) = (followed.text(), life.world.command.log(LAPTOP).await);
        let lines: Vec<&str> = told.lines().collect();
        let once = lines.iter().collect::<BTreeSet<_>>().len() == lines.len();
        // The database's host switches once more, as it lost its disk.
        let switched = log.out.lines().rfind(|line| line.contains("Switched"));
        let goes_on = switched.is_some_and(|line| lines.contains(&line));
        must(once && goes_on, guarantee, (told.as_str(), log))
    });
}

/// Writes a note to the app, and returns its position.
async fn noted(life: &Life) -> Option<u64> {
    let kept = async || life.note("notes").await.then_some(());
    life.until(LONG, kept).await?;
    life.book("notes", |book| book.acknowledged.last().map(|(at, _)| *at))
}

/// The log takes along what is in no copy of it yet. The bucket stays, and so does what admits each host to it.
#[test]
fn a_log_that_leaves_its_bucket_is_whole() {
    live(Files::default(), async |life| {
        let guarantee = "a_log_that_leaves_its_bucket_is_whole";
        let google = &life.world.stand_ins().google_cloud;
        life.world.deploy_first();
        deploys(life, 0).await?;
        let copied = async || life.world.back_up().map(|(_, last)| last);
        let copied = life.until(2 * LONG, copied).await;
        let last = noted(life).await;
        must(copied.is_some() && last > copied, guarantee, (copied, last))?;
        let admitted = || {
            let google = google.lock();
            (google.pools.clone(), google.providers.clone())
        };
        let before = admitted();

        let folder = |files: &mut Files| files.storage = "file:///srv/locket".to_owned();
        life.world.edit(folder).await;
        deploys(life, 0).await?;
        life.pass(LOOKS).await;
        must(admitted() == before, guarantee, admitted())?;
        life.world.unopened(true).await;
        must(noted(life).await > last, guarantee, "no note is taken")?;
        the_first_two(life).await?;

        // Somebody has deleted the pool by hand, and the locket goes to a bucket again.
        for pool in google.lock().pools.values_mut() {
            pool["state"] = json!("DELETED");
        }
        name(life, "another").await;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}
