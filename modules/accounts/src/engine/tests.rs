//! The engine against an in-memory provider with three kinds: `zone`, retired when undeclared;
//! `record`, after `zone`, deleted when undeclared; and `setting`, kept.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use expect_test::expect;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::observed::{AccountHeld, Listed as _, Stored};
use super::*;
use crate::http::Call;
use std::fmt::Write as _;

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
        .map(|key| (key.to_owned(), Failure::Refused(format!("list {key}"))))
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
        return Err(Failure::Refused(call));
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

/// Applies `plan`, returning each change reported as `<address> <outcome>`.
async fn applied(accounts: &Accounts<'_>, plan: &Plan) -> (Vec<String>, Observed) {
    let mut reports = Vec::new();
    let shown = |entry: &Entry| {
        (plan.entries.iter())
            .any(|shown| shown.address == entry.address && shown.change == entry.change)
    };
    let (observed, failed) = apply(accounts, shown, |address, outcome| {
        reports.push(format!("{address} {outcome}"));
    })
    .await;
    for failed in failed {
        reports.push(format!(
            "{}/{} failed {}",
            failed.provider, failed.account, failed.failure
        ));
    }
    (reports, observed)
}

fn changes(plan: &Plan) -> Vec<String> {
    plan.entries
        .iter()
        .map(|entry| format!("{} {}", entry.address, entry.change.word()))
        .collect()
}

const STACK: &str = r#"
zones = ["a"]
[records.www]
zone = "a"
value = "1.1.1.1"
ttl = 300
"#;

#[tokio::test]
async fn a_dependent_waits_for_what_it_follows_and_is_made_by_the_same_apply() {
    let accounts = accounts(&[("order", STACK)]);
    let plan = planned(&accounts).await;
    assert_eq!(
        changes(&plan),
        ["mem/order/zone/a create", "mem/order/record/www pending"]
    );
    expect![[r#"
        mem/order/zone/a create
        mem/order/record/www pending mem/order/zone/a
    "#]]
    .assert_eq(&render(&plan));

    let (reports, observed) = applied(&accounts, &plan).await;
    assert_eq!(
        reports,
        [
            "mem/order/zone/a created 1",
            "mem/order/record/www created 2"
        ]
    );
    let record = observed.get::<Record>("order", &"www".to_owned()).unwrap();
    assert_eq!(record.state.zone_id, "1");
    assert!(planned(&accounts).await.entries.is_empty());
}

#[tokio::test]
async fn each_undeclared_rule_and_each_change_of_a_declared_object() {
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
            "mem/rules/record/moved replace",
            "mem/rules/record/www update",
            "mem/rules/record/gone delete",
            "mem/rules/zone/old retire",
        ]
    );
    expect![[r#"
        mem/rules/record/moved replace zone_id: elsewhere -> 1
        mem/rules/record/www update ttl: 60 -> 300
        mem/rules/record/gone delete
        mem/rules/zone/old retire
        note mem/rules setting: `mine` is held and not declared, and kept
    "#]]
    .assert_eq(&render(&plan));

    let (reports, _) = applied(&accounts, &plan).await;
    assert_eq!(
        reports,
        [
            "mem/rules/record/moved replaced 9",
            "mem/rules/record/www updated 4",
            "mem/rules/record/gone deleted 6",
            "mem/rules/zone/old retired 2",
        ]
    );
    assert!(planned(&accounts).await.entries.is_empty());
}

// An object a change puts takes the place of the object of its id, whatever key its list gave it.
#[test]
fn a_changed_object_replaces_the_one_of_its_id() {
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

// A change that fails stops the later changes of its kind and of the kinds after it in its
// account; a kind not after it, and the other accounts, go on.
#[tokio::test]
async fn a_failure_stops_what_waits_on_it_and_the_rest_goes_on() {
    let files = ["stops", "goes"].map(|account| {
        world(account)
            .borrow_mut()
            .seed("zone", "a", &ZoneState { active: true });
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
        .insert("create record/r2".into());
    let accounts = accounts(&files);
    let plan = planned(&accounts).await;
    let (mut reports, observed) = applied(&accounts, &plan).await;
    reports.sort();
    assert_eq!(
        reports,
        [
            "mem/goes/record/r1 created 2",
            "mem/goes/record/r2 created 3",
            "mem/goes/record/r3 created 4",
            "mem/goes/setting/s created 5",
            "mem/stops/record/r1 created 2",
            "mem/stops/record/r2 failed refused: create record/r2",
            "mem/stops/record/r3 left an earlier change it waits on failed",
            "mem/stops/setting/s created 3",
        ]
    );
    assert!(observed.get::<Record>("stops", &"r3".to_owned()).is_none());
    assert!(observed.get::<Record>("goes", &"r3".to_owned()).is_some());
}

// A list that fails, or outlasts its limit, fails its kind and each kind after it: each object
// they declare fails, and a kind that declares none is noted unread; the other kinds and
// accounts plan.
#[tokio::test(start_paused = true)]
async fn a_list_that_outlasts_its_limit_fails_its_kind() {
    world("slow").borrow_mut().hang = true;
    let accounts = accounts(&[("slow", "zones = [\"a\"]"), ("quick", "zones = [\"a\"]")]);
    let plan = planned(&accounts).await;
    expect![[r#"
        mem/quick/zone/a create
        mem/slow/zone/a failed unknown: zone: hung
        note mem/slow record: not read: unknown: zone: hung
        note mem/slow setting: not read: unknown: setting: timed out after 1s
    "#]]
    .assert_eq(&render(&plan));
}

// A kind registered before a kind it comes after is a fault of the provider's code.
#[test]
#[should_panic]
fn a_kind_added_before_what_it_comes_after_panics() {
    let _ = Kinds::<Mem>::new().with::<Record>();
}

#[test]
fn a_file_the_provider_does_not_read_is_refused() {
    let error = read::<Mem>("x", &"zones = 3".parse().unwrap()).unwrap_err();
    assert!(matches!(error, crate::Error::File { .. }));
}

#[tokio::test]
async fn an_object_that_fails_to_read_stops_its_kind_and_is_shown() {
    world("unread")
        .borrow_mut()
        .fail
        .insert("list zone/b".into());
    let accounts = accounts(&[("unread", "zones = [\"a\", \"b\"]")]);
    let plan = planned(&accounts).await;
    expect![[r#"
        mem/unread/zone/b failed refused: list b
        mem/unread/zone/a create
    "#]]
    .assert_eq(&render(&plan));
    let (reports, _) = applied(&accounts, &plan).await;
    assert_eq!(
        reports,
        [
            "mem/unread/zone/b failed refused: list b",
            "mem/unread/zone/a left an earlier change it waits on failed",
        ]
    );
}

// A declared object at the key of an object another locket marks is refused, naming that
// locket, and the other locket's object is neither changed nor deleted.
#[tokio::test]
async fn an_object_another_locket_marks_is_never_touched() {
    world("shared").borrow_mut().foreign.extend(
        [("zone/a", "ops"), ("zone/b", "ops")]
            .map(|(object, owner)| (object.to_owned(), owner.to_owned())),
    );
    let accounts = accounts(&[("shared", "zones = [\"a\"]")]);
    let plan = planned(&accounts).await;
    expect![[r#"
        mem/shared/zone/a failed refused: `a` is locket `ops`'s
    "#]]
    .assert_eq(&render(&plan));
    let (reports, _) = applied(&accounts, &plan).await;
    expect![[r#"
        [
            "mem/shared/zone/a failed refused: `a` is locket `ops`'s",
        ]
    "#]]
    .assert_debug_eq(&reports);
    assert!(world("shared").borrow_mut().log.is_empty());
}

#[tokio::test]
async fn a_change_not_shown_is_left_and_one_the_provider_keeps_otherwise_fails() {
    let accounts = accounts(&[("shown", "zones = [\"a\"]")]);
    let shown = planned(&accounts).await;
    world("shown")
        .borrow_mut()
        .seed("zone", "a", &ZoneState { active: false });
    let (reports, _) = applied(&accounts, &shown).await;
    assert_eq!(reports, ["mem/shown/zone/a left changed since the plan"]);

    let plan = planned(&accounts).await;
    world("shown").borrow_mut().keep = true;
    let (reports, _) = applied(&accounts, &plan).await;
    assert_eq!(
        reports,
        [
            "mem/shown/zone/a failed the provider accepted the change and holds active: false -> true"
        ]
    );
}

// A shown change the new plan no longer holds is not made, and an account that can no longer be
// read is returned.
#[tokio::test]
async fn a_shown_change_no_longer_planned_is_not_made() {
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
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(
        reports[0].starts_with("mem/unread/zone/a failed "),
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

impl Change {
    /// Returns the change's word.
    #[must_use]
    pub(crate) fn word(&self) -> &'static str {
        match self {
            Change::Create => "create",
            Change::Update(_) => "update",
            Change::Replace(_) => "replace",
            Change::Delete => "delete",
            Change::Retire => "retire",
            Change::Pending(_) => "pending",
            Change::Failed(_) => "failed",
        }
    }
}

/// Returns `plan` as text: a line for each change, each account that could not be planned, and
/// each note.
pub(crate) fn render(plan: &Plan) -> String {
    let mut text = String::new();
    for entry in &plan.entries {
        let _ = write!(text, "{} {}", entry.address, entry.change.word());
        match &entry.change {
            Change::Update(differences) | Change::Replace(differences) => {
                let shown: Vec<String> = differences.iter().map(ToString::to_string).collect();
                let _ = write!(text, " {}", shown.join(", "));
            }
            Change::Pending(awaited) => {
                let _ = write!(text, " {awaited}");
            }
            Change::Failed(failure) => {
                let _ = write!(text, " {failure}");
            }
            Change::Create | Change::Delete | Change::Retire => {}
        }
        if let Some(effect) = entry.effect {
            let _ = write!(text, " ({effect})");
        }
        text.push('\n');
    }
    for failed in &plan.failed {
        let _ = writeln!(
            text,
            "{}/{} failed {}",
            failed.provider, failed.account, failed.failure
        );
    }
    for note in &plan.notes {
        let _ = writeln!(text, "note {note}");
    }
    text
}
