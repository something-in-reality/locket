//! The locket's bucket: whom it admits, that a locket changes none that it did not make, that a person
//! moves the log from one to another whole, and that a command goes on where the log in it begins again.

use std::time::Duration;

use serde_json::{Value, json};
use simulation::providers::google_cloud::{NUMBER, PROJECT, StandIn};
use simulation::providers::{Failing, Provider as _};

use crate::command::Ran;
use crate::days::live;
use crate::files::{CLOUD, Files, LAPTOP, VM};
use crate::guarantees::{Broken, in_the_end, the_first_two};
use crate::life::{HOURLY, LONG, Life};
use crate::nix::BUCKET;
use crate::stories::{deploys, must};

/// The time in which a controller looks for what drifted.
const LOOKS: Duration = Duration::from_secs(16 * 60);

/// The time in which a provider gives up a request that Google refuses, and says so.
const SOON: Duration = Duration::from_secs(5 * 60);

/// What a deploy says first of a database that does not answer.
const SILENT: &str = "the hosts go on without the database";

/// The pool of the locket's hosts.
const POOL: &str = "locket-example";

/// Returns Google's name for the pool in the project whose number is `number`.
fn pool(number: u64) -> String {
    format!("projects/{number}/locations/global/workloadIdentityPools/{POOL}")
}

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
        deploys(life, 0).await?;
        let made = google.lock().buckets[BUCKET].clone();
        let right = made["location"] == "US-CENTRAL1" && made["storageClass"] == "STANDARD";
        must(right, guarantee, &made)?;

        // What somebody sets by hand is set back: with the access token that there is, or with one more where
        // Google no longer takes that.
        for revoked in [false, true] {
            let tokens = {
                let mut google = google.lock();
                let bucket = google.buckets.get_mut(BUCKET).expect("it is made");
                bucket["storageClass"] = json!("NEARLINE");
                if revoked {
                    google.tokens.values_mut().for_each(|expires| *expires = 0);
                }
                google.tokens.len()
            };
            life.pass(LOOKS).await;
            let google = google.lock();
            let fetched = google.tokens.len() - tokens;
            let set_back = google.buckets[BUCKET] == made && fetched == usize::from(revoked);
            must(set_back, guarantee, (fetched, &google.buckets))?;
        }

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
        refused(life, &[&old], "it exists, and is not this locket's").await?;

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
        let pool = json!({ "description": "by hand", "state": "ACTIVE", "name": pool(NUMBER) });
        let google = &life.world.stand_ins().google_cloud;
        google.lock().pools.insert(POOL.to_owned(), pool);
        let guarantee = "a_locket_takes_no_pool_of_somebody_elses";
        let why = ["pool locket-example", "it exists, and is not this locket's"];
        let says = |out: &str| {
            let lines = out.lines();
            lines
                .filter(|line| why.iter().all(|why| line.contains(why)))
                .count()
        };
        // Nobody reaches the bucket, so the log says nothing: the provider itself does, once it is
        // asked and as the deploy gives up.
        let ran = life.world.command.deploy_losing(LAPTOP, &[]).await;
        let twice = ran.out.split_once(SILENT).map(|(_, out)| says(out)) == Some(2);
        must(twice && ran.code == 75, guarantee, ran)?;
        for changes in [false, true] {
            let edit = |files: &mut Files| files.host(VM).revision += u32::from(changes);
            life.world.edit(edit).await;
            let shown = life.world.command.diff(LAPTOP).await;
            let said = says(&shown.out) == 1 && shown.code == 1;
            must(said, guarantee, (changes, shown))?;
        }
        let google = google.lock();
        let kept = google.providers.is_empty() && google.folders.is_empty();
        must(kept && google.pools.len() == 1, guarantee, stored(&google))
    });
}

#[test]
fn a_wrong_number_of_the_project_is_said_and_admits_nobody() {
    live(Files::default(), async |life| {
        let guarantee = "a_wrong_number_of_the_project_is_said_and_admits_nobody";
        let google = &life.world.stand_ins().google_cloud;
        google.lock().number = NUMBER + 1;
        let ran = life.world.command.deploy_losing(LAPTOP, &[]).await;
        let why = format!(
            "the number of the project `{PROJECT}` is {}, not {NUMBER}: set `accounts.google-cloud",
            NUMBER + 1
        );
        let after = ran
            .out
            .split_once(SILENT)
            .map(|(_, out)| out.contains(&why));
        must(after == Some(true) && ran.code == 75, guarantee, ran)?;
        let shown = life.world.command.diff(LAPTOP).await;
        must(shown.out.contains(&why), guarantee, shown)?;
        {
            let mut google = google.lock();
            let admits = |policy: &Value| policy.to_string().contains("principal:");
            let nobody = !google.folders.is_empty() && !google.folders.values().any(admits);
            must(nobody, guarantee, stored(&google))?;
            // The number that the files have is the right one.
            google.number = NUMBER;
            google.pools.get_mut(POOL).expect("it is made")["name"] = json!(pool(NUMBER));
        }
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_refused_token_is_asked_for_again() {
    live(Files::default(), async |life| {
        let guarantee = "a_refused_token_is_asked_for_again";
        let google = &life.world.stand_ins().google_cloud;
        let another = "another".to_owned();
        let account = std::mem::replace(&mut google.lock().account.client_email, another);
        let ended = life.deploy(LAPTOP, SOON).await;
        must(ended.is_none(), guarantee, &ended)?;
        google.lock().account.client_email = account;
        let ended = life.ended(LAPTOP, LONG).await;
        let refused = "oauth2.googleapis.com answered 400";
        let right = |ended: &Ran| ended.code == 0 && ended.out.contains(refused);
        must(ended.as_ref().is_some_and(right), guarantee, &ended)?;
        in_the_end(life).await
    });
}

#[test]
fn a_deploy_says_what_keeps_the_log_from_its_storage() {
    live(Files::default(), async |life| {
        let guarantee = "a_deploy_says_what_keeps_the_log_from_its_storage";
        let refuses = |refused| {
            let failing = Failing {
                refused,
                ..Failing::default()
            };
            life.world.stand_ins().google_cloud.lock().fail(failing);
        };
        refuses(100);
        let ended = life.deploy(LAPTOP, SOON).await;
        must(ended.is_none(), guarantee, &ended)?;
        refuses(0);
        let ended = life.ended(LAPTOP, LONG).await;
        let says = |ended: &Ran| {
            let said = ended.out.split_once(SILENT).map(|(_, said)| said);
            let why = "acme: oauth2.googleapis.com refused the request with ";
            ended.code == 0 && said.is_some_and(|said| said.contains(why))
        };
        let right = ended.as_ref().is_some_and(says);
        must(right, guarantee, &ended)
    });
}

/// The storage can be read, and a right to make it is missing. Nobody deploys again once that is given.
#[test]
fn a_deploy_says_which_right_keeps_the_log_from_its_storage() {
    live(Files::default(), async |life| {
        let guarantee = "a_deploy_says_which_right_keeps_the_log_from_its_storage";
        let google = &life.world.stand_ins().google_cloud;
        let why = "does not have storage.buckets.create access";
        google.lock().creates_no_bucket = true;
        let ended = life.deploy(LAPTOP, SOON).await;
        must(ended.is_none(), guarantee, &ended)?;
        let shown = life.world.command.diff(LAPTOP).await;
        must(shown.out.contains(why), guarantee, shown)?;

        google.lock().creates_no_bucket = false;
        let ended = life.ended(LAPTOP, LONG).await;
        let says = |ended: &Ran| {
            let said = ended.out.split_once(SILENT).map(|(_, said)| said);
            ended.code == 0 && said.is_some_and(|said| said.contains(why))
        };
        let right = ended.as_ref().is_some_and(says);
        must(right, guarantee, &ended)?;
        in_the_end(life).await
    });
}

/// A person puts the log back by hand while a deploy runs. That deploy ends, though the restart of the hosts
/// may cut it short, and the next one succeeds. A command that follows the log goes on.
#[test]
fn a_command_goes_on_where_the_log_is_an_older_one() {
    live(Files::default(), async |life| {
        let guarantee = "a_command_goes_on_where_the_log_is_an_older_one";
        let revise = async || {
            let edit = |files: &mut Files| files.host(VM).revision += 1;
            life.world.edit(edit).await;
        };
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
        must(ended.is_some(), guarantee, &ended)?;
        deploys(life, 0).await?;

        life.pass(LONG).await;
        let (told, log) = (followed.text(), life.world.command.log(LAPTOP).await);
        let switched = log.out.lines().rfind(|line| line.contains("Switched"));
        let goes_on = switched.is_some_and(|line| told.lines().any(|told| told == line));
        must(goes_on, guarantee, (told.as_str(), log))
    });
}

/// Writes a note to the app, and returns its position.
async fn noted(life: &Life) -> Option<u64> {
    let kept = async || life.note("notes").await.then_some(());
    life.until(LONG, kept).await?;
    life.book("notes", |book| book.acknowledged.last().map(|(at, _)| *at))
}

/// Copies the log to the storage at `to`, and gives that to the locket. The log goes on whole.
async fn moves(life: &Life, from: &str, to: &str) -> Result<(), Broken> {
    let guarantee = "a_log_goes_on_where_it_is_copied_to";
    let last = noted(life).await;
    must(last.is_some(), guarantee, "no note is taken")?;
    life.world.stop(CLOUD).await;
    life.world.copy(from, to).await;
    life.world.start(CLOUD).await;
    let edit = |files: &mut Files| files.storage = to.to_owned();
    life.world.edit(edit).await;
    let diff = life.world.command.diff(LAPTOP).await;
    let says = diff.out.contains("the log begins empty, unless you copy");
    must(says, guarantee, diff)?;
    deploys(life, 0).await?;
    must(noted(life).await > last, guarantee, "no note is taken")?;
    the_first_two(life).await
}

/// The bucket that the locket leaves stays, and so does what admits each host to it.
#[test]
fn a_log_goes_on_where_it_is_copied_to() {
    live(Files::default(), async |life| {
        let guarantee = "a_log_goes_on_where_it_is_copied_to";
        let google = &life.world.stand_ins().google_cloud;
        let (bucket, folder) = (format!("gs://{BUCKET}"), "file:///srv/locket");
        deploys(life, 0).await?;
        let admitted = || {
            let google = google.lock();
            (google.pools.clone(), google.providers.clone())
        };
        let before = admitted();
        moves(life, &bucket, folder).await?;
        life.pass(LOOKS).await;
        must(admitted() == before, guarantee, admitted())?;

        // Somebody has deleted the pool by hand, and the locket goes to a bucket again.
        for pool in google.lock().pools.values_mut() {
            pool["state"] = json!("DELETED");
        }
        moves(life, folder, "gs://another").await?;
        in_the_end(life).await
    });
}

#[test]
fn the_database_moves_while_its_host_is_off() {
    live(Files::default(), async |life| {
        let guarantee = "the_database_moves_while_its_host_is_off";
        deploys(life, 0).await?;
        let last = noted(life).await;
        life.world.stop(CLOUD).await;
        let edit = |files: &mut Files| files.database = VM.to_owned();
        life.world.edit(edit).await;
        life.deploy(LAPTOP, LONG).await;
        life.world.start(CLOUD).await;
        deploys(life, 0).await?;
        must(noted(life).await > last, guarantee, "no note is taken")?;
        in_the_end(life).await
    });
}

#[test]
fn the_log_has_each_backup_and_a_diff_names_a_host_without_a_new_one() {
    live(Files::default(), async |life| {
        let guarantee = "the_log_has_each_backup";
        let world = &life.world;
        deploys(life, 0).await?;
        life.pass(HOURLY).await;
        let log = world.command.log(LAPTOP).await.out;
        let made = [LAPTOP, VM, CLOUD].map(|host| {
            format!(
                "Backed up {host}, 1234 files with 5.0 GiB: 12.0 MiB are new, and the repository has 40.0 GiB"
            )
        });
        must(made.iter().all(|made| log.contains(made)), guarantee, log)?;

        for host in [LAPTOP, VM] {
            world.break_backup(host, true);
        }
        life.pass(HOURLY).await;
        let log = world.command.log(LAPTOP).await.out;
        let failed = [
            "error: `locket-backup` on laptop failed: exit code 1",
            "error: `locket-backup.service` on vm failed: exit-code",
        ];
        let failed =
            failed.map(|failed| format!("{failed}\n    error: the storage does not answer\n"));
        must(
            failed.iter().all(|failed| log.contains(failed)),
            guarantee,
            log,
        )?;
        let old = async || {
            let diff = world.command.diff(LAPTOP).await.out;
            [LAPTOP, VM, CLOUD]
                .map(|host| diff.contains(&format!("the newest backup of {host} is of ")))
        };
        must(old().await == [false; 3], guarantee, old().await)?;
        life.pass(24 * HOURLY).await;
        must(old().await == [true, true, false], guarantee, old().await)?;

        for host in [LAPTOP, VM] {
            world.break_backup(host, false);
        }
        life.pass(HOURLY).await;
        let log = world.command.log(LAPTOP).await.out;
        let again = [
            "Recovered `locket-backup` on laptop",
            "Recovered `locket-backup.service` on vm",
        ];
        must(
            again.iter().all(|again| log.contains(again)),
            guarantee,
            log,
        )?;
        must(old().await == [false; 3], guarantee, old().await)
    });
}
