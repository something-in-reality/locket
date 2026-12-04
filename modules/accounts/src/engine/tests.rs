//! The engine against an in-memory provider with three kinds: `zone`, retired when undeclared;
//! `record`, after `zone`, deleted when undeclared; and `setting`, kept.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use super::observed::{AccountHeld, Listed as _, Stored};
use super::plan::{Difference, Note};
use super::*;
use crate::http::Call;
use crate::test_utils::answered;

/// What an account's provider holds, shared between a test and the client its account opens.
#[derive(Default)]
struct World {
    held: BTreeMap<(&'static str, String), (String, serde_json::Value)>,
    next: u32,
    log: Vec<String>,
    /// Calls that fail, as `<verb> <kind>/<key>`.
    fail: BTreeSet<String>,
    hang: bool,
    /// Whether an update is accepted and leaves the object as it was.
    keep: bool,
    /// Objects another locket marks, as `<kind>/<key>`, each with that locket's id.
    foreign: BTreeMap<String, String>,
    /// What each creation waits at, once as many as it counts wait there.
    meet: Option<Arc<tokio::sync::Barrier>>,
}

thread_local! {
    static WORLDS: RefCell<BTreeMap<String, Arc<Mutex<World>>>> = const { RefCell::new(BTreeMap::new()) };
}

fn world(account: &str) -> Handle {
    WORLDS
        .with(|worlds| {
            worlds
                .borrow_mut()
                .entry(account.to_owned())
                .or_default()
                .clone()
        })
        .into()
}

/// A test's hold of an account's world.
struct Handle(Arc<Mutex<World>>);

impl From<Arc<Mutex<World>>> for Handle {
    fn from(world: Arc<Mutex<World>>) -> Self {
        Handle(world)
    }
}

impl Handle {
    /// Returns the world, to read or change.
    fn borrow_mut(&self) -> MutexGuard<'_, World> {
        self.0.lock().expect("a test's world is never poisoned")
    }

    /// Returns the world, to read.
    fn borrow(&self) -> MutexGuard<'_, World> {
        self.borrow_mut()
    }
}

impl World {
    fn seed<S: Serialize>(&mut self, kind: &'static str, key: &str, state: &S) -> String {
        self.next += 1;
        let id = self.next.to_string();
        self.held.insert(
            (kind, key.to_owned()),
            (id.clone(), serde_json::to_value(state).unwrap()),
        );
        id
    }
}

struct Mem;

struct Mock {
    world: Handle,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct File {
    zones: BTreeSet<String>,
    records: BTreeMap<String, RecordFile>,
    settings: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct RecordFile {
    zone: String,
    value: String,
    ttl: u32,
}

impl Provider for Mem {
    const NAME: &'static str = "mem";
    const WIDTH: usize = 4;
    type Account = File;
    type Client<'a> = Mock;

    fn kinds() -> Kinds<Mem> {
        Kinds::new()
            .with::<Zone>()
            .with::<Record>()
            .with::<Setting>()
    }
}

fn list<K>(c: &Mock) -> Call<Listing<K>>
where
    K: Kind<Provider = Mem, Key = String>,
    K::State: DeserializeOwned,
{
    let world = c.world.borrow();
    if world.hang {
        return Err(Failure::Unknown(String::from("hung")));
    }
    let held = world
        .held
        .iter()
        .filter(|((kind, _), _)| *kind == K::NAME)
        .map(|((_, key), (id, state))| Held {
            key: key.clone(),
            id: id.clone(),
            state: serde_json::from_value(state.clone()).unwrap(),
        })
        .collect();
    let failed = (world.fail.iter())
        .filter_map(|call| call.strip_prefix(&format!("list {}/", K::NAME)))
        .map(|key| (key.to_owned(), answered(&format!("list {key}"))))
        .collect();
    let foreign = (world.foreign.iter())
        .filter_map(|(object, owner)| {
            let key = object.strip_prefix(&format!("{}/", K::NAME))?;
            Some((key.to_owned(), owner.clone()))
        })
        .collect();
    Ok(Listing {
        held,
        failed,
        foreign,
        ..Listing::default()
    })
}

fn make<K>(c: &Mock, verb: &str, key: &str, state: &K::State, id: Option<&str>) -> Call<Held<K>>
where
    K: Kind<Provider = Mem, Key = String>,
    K::State: DeserializeOwned,
{
    let mut world = c.world.borrow_mut();
    let call = format!("{verb} {}/{key}", K::NAME);
    if world.fail.contains(&call) {
        return Err(answered(&call));
    }
    world.log.push(call);
    let id = match id {
        Some(id) => id.to_owned(),
        None => {
            world.next += 1;
            world.next.to_string()
        }
    };
    let slot = (K::NAME, key.to_owned());
    if world.keep && verb == "update" {
        let (_, value) = world.held[&slot].clone();
        return Ok(Held {
            key: key.to_owned(),
            id,
            state: serde_json::from_value(value).unwrap(),
        });
    }
    let value = serde_json::to_value(state).unwrap();
    world.held.insert(slot, (id.clone(), value));
    Ok(Held {
        key: key.to_owned(),
        id,
        state: state.clone(),
    })
}

fn unmake<K: Kind<Provider = Mem, Key = String>>(c: &Mock, held: &Held<K>) -> Call<()> {
    let mut world = c.world.borrow_mut();
    world.log.push(format!("delete {}/{}", K::NAME, held.key));
    world
        .held
        .remove(&(K::NAME, held.key.clone()))
        .map(|_| ())
        .ok_or_else(|| Failure::Absent(held.key.clone()))
}

macro_rules! calls {
    () => {
        async fn list(
            c: &Client<'_, Self>,
            _: &[(String, Known<Self::State>)],
        ) -> Call<Listing<Self>> {
            list(c)
        }
        async fn create(
            c: &Client<'_, Self>,
            key: &String,
            desired: &Self::State,
        ) -> Call<Held<Self>> {
            let meet = c.world.borrow().meet.clone();
            if let Some(meet) = meet {
                meet.wait().await;
            }
            make(c, "create", key, desired, None)
        }
        async fn update(
            c: &Client<'_, Self>,
            held: &Held<Self>,
            desired: &Self::State,
        ) -> Call<Held<Self>> {
            make(c, "update", &held.key, desired, Some(&held.id))
        }
        async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
            unmake(c, held)
        }
    };
}

#[derive(Debug, Clone, Copy)]
struct Zone;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct ZoneState {
    active: bool,
}

impl Kind for Zone {
    type Provider = Mem;
    type Key = String;
    type State = ZoneState;
    const NAME: &'static str = "zone";
    const UNDECLARED: Undeclared<ZoneState> = Undeclared::Retire(|_| ZoneState { active: false });

    fn desired(cx: &Context<'_, Mem>) -> Result<Vec<(String, Known<ZoneState>)>, Refused> {
        Ok(cx
            .file
            .zones
            .iter()
            .map(|zone| (zone.clone(), Known::Now(ZoneState { active: true })))
            .collect())
    }

    calls!();
}

#[derive(Debug, Clone, Copy)]
struct Record;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct RecordState {
    zone_id: String,
    value: String,
    ttl: u32,
}

impl Kind for Record {
    type Provider = Mem;
    type Key = String;
    type State = RecordState;
    const NAME: &'static str = "record";
    const AFTER: &[&'static str] = &["zone"];

    fn desired(cx: &Context<'_, Mem>) -> Result<Vec<(String, Known<RecordState>)>, Refused> {
        cx.file
            .records
            .iter()
            .map(|(name, record)| {
                let known = match cx.observed.get::<Zone>(cx.account, &record.zone) {
                    Some(zone) => Known::Now(RecordState {
                        zone_id: zone.id.clone(),
                        value: record.value.clone(),
                        ttl: record.ttl,
                    }),
                    None => Known::After(Address {
                        provider: Mem::NAME,
                        account: cx.account.to_owned(),
                        kind: Zone::NAME,
                        key: record.zone.clone(),
                    }),
                };
                Ok((name.clone(), known))
            })
            .collect()
    }

    fn replaces(held: &RecordState, desired: &RecordState) -> bool {
        held.zone_id != desired.zone_id
    }

    calls!();
}

#[derive(Debug, Clone, Copy)]
struct Setting;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct SettingState {
    value: String,
}

impl Kind for Setting {
    type Provider = Mem;
    type Key = String;
    type State = SettingState;
    const NAME: &'static str = "setting";
    const UNDECLARED: Undeclared<SettingState> = Undeclared::Keep;
    const LIMIT: Duration = Duration::from_secs(1);

    fn desired(cx: &Context<'_, Mem>) -> Result<Vec<(String, Known<SettingState>)>, Refused> {
        Ok(cx
            .file
            .settings
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    Known::Now(SettingState {
                        value: value.clone(),
                    }),
                )
            })
            .collect())
    }

    async fn list(c: &Client<'_, Self>, _: &[(String, Known<Self::State>)]) -> Call<Listing<Self>> {
        if c.world.borrow().hang {
            std::future::pending::<()>().await;
        }
        list(c)
    }
    async fn create(c: &Client<'_, Self>, key: &String, desired: &Self::State) -> Call<Held<Self>> {
        make(c, "create", key, desired, None)
    }
    async fn update(
        c: &Client<'_, Self>,
        held: &Held<Self>,
        desired: &Self::State,
    ) -> Call<Held<Self>> {
        make(c, "update", &held.key, desired, Some(&held.id))
    }
    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        unmake(c, held)
    }
}

fn accounts(files: &[(&str, &str)]) -> Accounts<'static> {
    let mut accounts = Accounts::new(crate::locket::Locket::empty());
    for (account, file) in files {
        let client = Mock {
            world: world(account),
        };
        let file = read::<Mem>(account, &file.parse().unwrap()).unwrap();
        accounts.add::<Mem>(account, file, Ok(client));
    }
    accounts
}

/// Returns the plan of `accounts` as it is held.
async fn planned(accounts: &Accounts<'_>) -> Plan {
    plan(accounts, &observe(accounts).await)
}

/// Applies `plan`, returning each change reported, by its address, then each account that
/// failed, by `<provider>/<account>`.
async fn applied(accounts: &Accounts<'_>, plan: &Plan) -> (Vec<(String, Outcome)>, Observed) {
    let mut reports = Vec::new();
    let shown = |entry: &Entry| {
        (plan.entries.iter())
            .any(|shown| shown.address == entry.address && shown.change == entry.change)
    };
    let (observed, failed) = apply(accounts, shown, |address, outcome| {
        reports.push((address.to_string(), outcome.clone()));
    })
    .await;
    for failed in failed {
        let account = format!("{}/{}", failed.provider, failed.account);
        reports.push((account, Outcome::Failed(failed.failure)));
    }
    (reports, observed)
}

/// Returns the report of `address` made with the word `word`, the object's id `id`.
fn made(address: &str, word: &'static str, id: &str) -> (String, Outcome) {
    (address.to_owned(), Outcome::Made(word, id.to_owned()))
}

/// Returns the address of the object of kind `K` at `key` in the account `account`.
fn address<K: Kind<Key = String>>(account: &str, key: &str) -> Address {
    Address::of::<K>(account, &key.to_owned())
}

const STACK: &str = r#"
zones = ["a"]
[records.www]
zone = "a"
value = "1.1.1.1"
ttl = 300
"#;

// An object whose state waits on another is pending on it, and the apply that makes the other
// makes it too.
#[tokio::test]
async fn dependent_waits_for_what_it_follows_and_is_made_by_the_same_apply() {
    let accounts = accounts(&[("order", STACK)]);
    let plan = planned(&accounts).await;
    assert_eq!(
        changes(&plan),
        [
            entry("mem/order/zone/a", Change::Create),
            entry(
                "mem/order/record/www",
                Change::Pending(address::<Zone>("order", "a"))
            ),
        ]
    );

    let (reports, observed) = applied(&accounts, &plan).await;
    assert_eq!(
        reports,
        [
            made("mem/order/zone/a", "created", "1"),
            made("mem/order/record/www", "created", "2"),
        ]
    );
    let record = observed.get::<Record>("order", &"www".to_owned()).unwrap();
    assert_eq!(record.state.zone_id, "1");
    assert!(planned(&accounts).await.entries.is_empty());
}

// A held object the declaration does not state is deleted, retired or kept as its kind says; a
// declared one that differs is updated, or replaced where its kind needs a new object.
#[tokio::test]
async fn undeclared_object_follows_its_kind_and_a_differing_one_changes() {
    let rules = world("rules");
    {
        let mut zones = rules.borrow_mut();
        let a = zones.seed("zone", "a", &ZoneState { active: true });
        zones.seed("zone", "old", &ZoneState { active: true });
        zones.seed("zone", "retired", &ZoneState { active: false });
        let record = |zone: &str, ttl| RecordState {
            zone_id: zone.into(),
            value: "v".into(),
            ttl,
        };
        zones.seed("record", "www", &record(&a, 60));
        zones.seed("record", "moved", &record("elsewhere", 300));
        zones.seed("record", "gone", &record(&a, 300));
        zones.seed("record", "same", &record(&a, 300));
        zones.seed("setting", "mine", &SettingState { value: "x".into() });
    }
    let file = r#"
zones = ["a"]
[records.www]
zone = "a"
value = "v"
ttl = 300
[records.moved]
zone = "a"
value = "v"
ttl = 300
[records.same]
zone = "a"
value = "v"
ttl = 300
"#;
    let accounts = accounts(&[("rules", file)]);
    let plan = planned(&accounts).await;
    assert_eq!(
        changes(&plan),
        [
            entry(
                "mem/rules/record/moved",
                Change::Replace(vec![difference("zone_id", json!("elsewhere"), json!("1"))])
            ),
            entry(
                "mem/rules/record/www",
                Change::Update(vec![difference("ttl", json!(60), json!(300))])
            ),
            entry("mem/rules/record/gone", Change::Delete),
            entry("mem/rules/zone/old", Change::Retire),
        ]
    );
    assert_eq!(
        plan.notes,
        [Note {
            provider: "mem",
            account: String::from("rules"),
            kind: "setting",
            text: String::from("`mine` is held and not declared, and kept"),
        }]
    );

    let (reports, _) = applied(&accounts, &plan).await;
    assert_eq!(
        reports,
        [
            made("mem/rules/record/moved", "replaced", "9"),
            made("mem/rules/record/www", "updated", "4"),
            made("mem/rules/record/gone", "deleted", "6"),
            made("mem/rules/zone/old", "retired", "2"),
        ]
    );
    assert!(planned(&accounts).await.entries.is_empty());
}

// An object a change puts takes the place of the object of its id, whatever key its list gave it.
#[test]
fn changed_object_replaces_the_one_of_its_id() {
    let held = |key: &str| Held::<Record> {
        key: key.to_owned(),
        id: String::from("7"),
        state: RecordState {
            zone_id: String::from("1"),
            value: String::from("v"),
            ttl: 300,
        },
    };
    let mut stored = Stored::<Record> {
        held: BTreeMap::from([(String::from("listed"), held("listed"))]),
        notes: Vec::new(),
        failed: BTreeMap::new(),
        foreign: BTreeMap::new(),
    };
    stored.put(Box::new(held("matched")));
    assert_eq!(Vec::from_iter(stored.held.keys()), ["matched"]);
}

// A change that fails stops the later changes of the kinds after it in its account; a kind not
// after it, and the other accounts, go on. The changes of one kind are made at once.
#[tokio::test]
async fn failure_stops_what_waits_on_it_and_the_rest_goes_on() {
    let files = ["stops", "goes"].map(|account| {
        world(account)
            .borrow_mut()
            .seed("zone", "a", &ZoneState { active: true });
        let file = r#"
zones = ["a", "b"]
[records.r1]
zone = "a"
value = "v"
ttl = 1
[records.r2]
zone = "a"
value = "v"
ttl = 2
[records.r3]
zone = "a"
value = "v"
ttl = 3
[settings]
s = "on"
"#;
        (account, file)
    });
    world("stops")
        .borrow_mut()
        .fail
        .insert("create zone/b".into());
    let accounts = accounts(&files);
    let plan = planned(&accounts).await;
    let (mut reports, observed) = applied(&accounts, &plan).await;
    reports.sort_by(|(a, _), (b, _)| a.cmp(b));
    let (stopped, reports): (Vec<_>, Vec<_>) =
        (reports.into_iter()).partition(|(address, _)| address.starts_with("mem/stops/record/"));
    assert!(
        stopped
            .iter()
            .all(|(_, outcome)| matches!(outcome, Outcome::Left(_)))
            && stopped.len() == 3,
        "{stopped:?}"
    );
    let refused = Outcome::Failed(answered("create zone/b"));
    assert_eq!(
        reports,
        [
            made("mem/goes/record/r1", "created", "3"),
            made("mem/goes/record/r2", "created", "4"),
            made("mem/goes/record/r3", "created", "5"),
            made("mem/goes/setting/s", "created", "6"),
            made("mem/goes/zone/b", "created", "2"),
            made("mem/stops/setting/s", "created", "2"),
            (String::from("mem/stops/zone/b"), refused),
        ]
    );
    assert!(observed.get::<Record>("stops", &"r3".to_owned()).is_none());
    assert!(observed.get::<Record>("goes", &"r3".to_owned()).is_some());
}

// The changes of one kind in an account are made at once: two creations that each wait for the
// other both end.
#[tokio::test(start_paused = true)]
async fn changes_of_one_kind_are_made_at_once() {
    world("meets")
        .borrow_mut()
        .seed("zone", "a", &ZoneState { active: true });
    world("meets").borrow_mut().meet = Some(Arc::new(tokio::sync::Barrier::new(2)));
    let file = r#"
zones = ["a"]
[records.r1]
zone = "a"
value = "v"
ttl = 1
[records.r2]
zone = "a"
value = "v"
ttl = 2
"#;
    let accounts = accounts(&[("meets", file)]);
    let plan = planned(&accounts).await;
    let applied = tokio::time::timeout(Duration::from_secs(3600), applied(&accounts, &plan));
    let (reports, _) = applied.await.expect("the creations meet");
    let mut made: Vec<&str> = (reports.iter())
        .filter(|(_, outcome)| matches!(outcome, Outcome::Made("created", _)))
        .map(|(address, _)| address.as_str())
        .collect();
    made.sort_unstable();
    assert_eq!(made, ["mem/meets/record/r1", "mem/meets/record/r2"]);
}

// A list that fails, or outlasts its limit, fails its kind and each kind after it: each object
// they declare fails, and a kind that declares none is noted unread; the other kinds and
// accounts plan.
#[tokio::test(start_paused = true)]
async fn list_that_outlasts_its_limit_fails_its_kind() {
    world("slow").borrow_mut().hang = true;
    let accounts = accounts(&[("slow", "zones = [\"a\"]"), ("quick", "zones = [\"a\"]")]);
    let plan = planned(&accounts).await;
    let hung = Failure::Unknown(String::from("zone: hung"));
    assert_eq!(
        changes(&plan),
        [
            entry("mem/quick/zone/a", Change::Create),
            entry("mem/slow/zone/a", Change::Failed(hung)),
        ]
    );
    let note = |kind, text: &str| Note {
        provider: "mem",
        account: String::from("slow"),
        kind,
        text: text.to_owned(),
    };
    assert_eq!(
        plan.notes,
        [
            note("record", "not read: unknown: zone: hung"),
            note("setting", "not read: unknown: setting: timed out after 1s"),
        ]
    );
}

// A kind registered before a kind it comes after is a fault of the provider's code.
#[test]
#[should_panic]
fn kind_added_before_what_it_comes_after_panics() {
    let _ = Kinds::<Mem>::new().with::<Record>();
}

#[test]
fn file_the_provider_does_not_read_is_refused() {
    let error = read::<Mem>("x", &"zones = 3".parse().unwrap()).unwrap_err();
    assert!(matches!(error, crate::Error::File { .. }));
}

// An object that fails to read fails its plan and stops its kind's other changes.
#[tokio::test]
async fn object_that_fails_to_read_stops_its_kind() {
    world("unread")
        .borrow_mut()
        .fail
        .insert("list zone/b".into());
    let accounts = accounts(&[("unread", "zones = [\"a\", \"b\"]")]);
    let plan = planned(&accounts).await;
    let refused = answered("list b");
    assert_eq!(
        changes(&plan),
        [
            entry("mem/unread/zone/b", Change::Failed(refused.clone())),
            entry("mem/unread/zone/a", Change::Create),
        ]
    );
    let (reports, _) = applied(&accounts, &plan).await;
    assert!(
        matches!(
            reports.as_slice(),
            [(b, Outcome::Failed(failure)), (a, Outcome::Left(_))]
                if b == "mem/unread/zone/b" && *failure == refused && a == "mem/unread/zone/a"
        ),
        "{reports:?}"
    );
}

// A declared object at the key of an object another locket marks is refused, and the other
// locket's object is neither changed nor deleted.
#[tokio::test]
async fn object_another_locket_marks_is_never_touched() {
    world("shared").borrow_mut().foreign.extend(
        [("zone/a", "ops"), ("zone/b", "ops")]
            .map(|(object, owner)| (object.to_owned(), owner.to_owned())),
    );
    let accounts = accounts(&[("shared", "zones = [\"a\"]")]);
    let plan = planned(&accounts).await;
    assert!(
        matches!(
            changes(&plan).as_slice(),
            [(address, Change::Failed(Failure::Refused(_)))] if address == "mem/shared/zone/a"
        ),
        "{plan:?}"
    );
    let (reports, _) = applied(&accounts, &plan).await;
    assert!(
        matches!(
            reports.as_slice(),
            [(address, Outcome::Failed(Failure::Refused(_)))] if address == "mem/shared/zone/a"
        ),
        "{reports:?}"
    );
    assert!(world("shared").borrow_mut().log.is_empty());
}

// A change the account no longer needs since the plan is left; one the provider accepts and
// leaves as it was fails, naming what it holds.
#[tokio::test]
async fn change_not_shown_is_left_and_one_the_provider_keeps_otherwise_fails() {
    let accounts = accounts(&[("shown", "zones = [\"a\"]")]);
    let shown = planned(&accounts).await;
    world("shown")
        .borrow_mut()
        .seed("zone", "a", &ZoneState { active: false });
    let (reports, _) = applied(&accounts, &shown).await;
    assert!(
        matches!(reports.as_slice(), [(_, Outcome::Left(_))]),
        "{reports:?}"
    );

    let plan = planned(&accounts).await;
    world("shown").borrow_mut().keep = true;
    let (reports, _) = applied(&accounts, &plan).await;
    assert!(
        matches!(
            reports.as_slice(),
            [(address, Outcome::Failed(Failure::Kept(_)))] if address == "mem/shown/zone/a"
        ),
        "{reports:?}"
    );
}

// A shown change the new plan no longer holds is not made, and an account that can no longer be
// read is returned.
#[tokio::test]
async fn shown_change_no_longer_planned_is_not_made() {
    let accounts = accounts(&[("gone", "zones = [\"a\"]")]);
    let shown = planned(&accounts).await;
    world("gone")
        .borrow_mut()
        .seed("zone", "a", &ZoneState { active: true });
    let (reports, _) = applied(&accounts, &shown).await;
    assert!(reports.is_empty(), "{reports:?}");

    let accounts = self::accounts(&[("unread", "zones = [\"a\"]")]);
    let shown = planned(&accounts).await;
    world("unread").borrow_mut().hang = true;
    let (reports, _) = applied(&accounts, &shown).await;
    assert!(
        matches!(
            reports.as_slice(),
            [(address, Outcome::Failed(_))] if address == "mem/unread/zone/a"
        ),
        "{reports:?}"
    );
}

impl Observed {
    /// Holds `held` as the objects of kind `K` that `account` held, beside what it holds of other
    /// kinds, as a test states them.
    pub(crate) fn with<K: Kind>(mut self, account: &str, held: Vec<Held<K>>) -> Observed {
        let stored = Stored::<K> {
            held: held
                .into_iter()
                .map(|held| (held.key.clone(), held))
                .collect(),
            notes: Vec::new(),
            failed: BTreeMap::new(),
            foreign: BTreeMap::new(),
        };
        let entry = self
            .accounts
            .entry(<K::Provider as Provider>::NAME)
            .or_default()
            .entry(account.to_owned())
            .or_insert_with(|| Ok(AccountHeld::default()));
        if let Ok(account) = entry {
            account.kinds.insert(K::NAME, Ok(Box::new(stored)));
        }
        self
    }
}

/// Returns each entry of `plan` as its address and its change.
pub(crate) fn changes(plan: &Plan) -> Vec<(String, Change)> {
    let entries = plan.entries.iter();
    entries
        .map(|entry| (entry.address.to_string(), entry.change.clone()))
        .collect()
}

/// Returns the entry of the object at `address` with `change`, as [`changes`] lists it.
pub(crate) fn entry(address: &str, change: Change) -> (String, Change) {
    (address.to_owned(), change)
}

/// Returns the difference of `field`, held as `held` and declared as `declared`.
pub(crate) fn difference(field: &str, held: Json, declared: Json) -> Difference {
    Difference {
        field: field.to_owned(),
        held,
        declared,
    }
}

/// Returns each of `held` as its key, its id and its state.
pub(crate) fn held<K: Kind>(held: &[Held<K>]) -> Vec<(K::Key, String, K::State)> {
    let held = held.iter();
    held.map(|held| (held.key.clone(), held.id.clone(), held.state.clone()))
        .collect()
}
