//! The provider through [`Provider`], against Cloudflare's, Resend's and Compute's APIs served on
//! loopback and Cloud Storage and IAM's service accounts in memory: what the `development` locket
//! requires planned onto empty accounts, a requirement no account holds, and an apply.

use std::collections::BTreeMap;

use expect_test::expect;
use google_cloud_auth::credentials::anonymous;
use provider::{Outcome, Provider as _, Required, Requirement};
use secrecy::SecretString;
use serde_json::{Value as Json, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Accounts, Endpoints};
use crate::google_cloud::{self, fake};
use crate::locket::Unmet;
use crate::test_utils::{self, host, name, requirements, root, table};

/// The project of the locket's cloud hosts.
const PROJECT: &str = "esther-516506";

/// The zones of the accounts.
const ZONES: [&str; 3] = ["012.dev", "dylan-jude.com", "esther-research.org"];

/// The UDP port each NixOS host's endpoint binds, which its firewall admits.
fn port() -> Json {
    json!({ "start": 23566, "end": 23566 })
}

/// What the locket `development` requires: `laptop`, a Mac; `dev`, its guest, whose service
/// `rustic-backup` writes its bucket `backup` a snapshot daily; `exeter`, a cloud host snapshotted daily, which serves mail and the edge at its
/// names, with the mail records of `dylan-jude.com`; and `build`, a cloud host that builds. Every
/// NixOS host's firewall admits its endpoint's port; `exeter`'s also admits the mail and HTTPS
/// ports.
fn development() -> Required {
    let root = root();
    let mut required = test_utils::required(&root, "development");
    let nothing = requirements(json!({}));
    host(
        &root,
        &mut required,
        "laptop",
        "aarch64-darwin",
        None,
        nothing,
    );
    let guest = table(
        "hypervisor",
        "host = \"laptop\"\nmemory = \"12GiB\"\ndisk = \"200GiB\"",
    );
    let dev = requirements(json!({
        "ports": { "udp": [port()] },
        "buckets": { "backup": { "services": ["rustic-backup"], "every": "1d" } },
    }));
    host(
        &root,
        &mut required,
        "dev",
        "aarch64-linux",
        Some(guest),
        dev,
    );
    let cloud = |machine_type: &str, disk: &str, snapshots: &str| {
        table(
            "google-cloud",
            &format!(
                "project = \"{PROJECT}\"\nzone = \"australia-southeast1-b\"\n\
                 machine-type = \"{machine_type}\"\ndisk = \"{disk}\"\n{snapshots}"
            ),
        )
    };
    let snapshots = "snapshots = { every = \"1d\", keep = \"14d\" }";
    let exeter = requirements(json!({
        "names": ["mail.dylan-jude.com", "hello.dylan-jude.com"],
        "records": [
            { "name": "dylan-jude.com", "type": "MX", "value": "10 mail.dylan-jude.com" },
            { "name": "dylan-jude.com", "type": "TXT", "value": "v=spf1 mx -all" },
            { "name": "_dmarc.dylan-jude.com", "type": "TXT",
              "value": "v=DMARC1; p=quarantine; rua=mailto:dyl@dylan-jude.com" },
        ],
        "ports": {
            "tcp": [{ "start": 25, "end": 25 }, { "start": 443, "end": 443 },
                    { "start": 465, "end": 465 }, { "start": 993, "end": 993 }],
            "udp": [{ "start": 443, "end": 443 }, port()],
        },
    }));
    let machine = cloud("c4a-standard-1", "50GiB", snapshots);
    host(
        &root,
        &mut required,
        "exeter",
        "aarch64-linux",
        Some(machine),
        exeter,
    );
    let build = requirements(json!({ "ports": { "udp": [port()] } }));
    let machine = cloud("c4a-standard-8", "150GiB", "");
    host(
        &root,
        &mut required,
        "build",
        "aarch64-linux",
        Some(machine),
        build,
    );
    required
}

/// The accounts of `accounts/` as the locket declares them, beside GitHub's, which nothing the
/// locket requires reaches: three zones, the project and the Resend team.
fn files() -> crate::files::Files {
    let number = "number = 655223258506\nbilling-export = \"esther-516506.billing\"";
    let team = "[domains.\"dylan-jude.com\"]\nregion = \"ap-northeast-1\"";
    let mut files: Vec<(&str, &str, &str)> =
        ZONES.iter().map(|zone| ("cloudflare", *zone, "")).collect();
    files.push(("google-cloud", PROJECT, number));
    files.push(("resend", "dylan-jude", team));
    test_utils::files(&files)
}

/// The fakes of the accounts: Cloudflare's and Resend's APIs and Compute's with IAM's workload
/// identity pools, each on its own loopback server, and Cloud Storage and IAM's service accounts
/// in memory.
struct Fakes {
    cloudflare: MockServer,
    resend: MockServer,
    google: MockServer,
    storage: fake::Project,
}

impl Fakes {
    /// Returns the fakes of accounts that hold nothing: each zone found and holding no record,
    /// the team no domain, and the project nothing.
    async fn empty() -> Fakes {
        let fakes = Fakes {
            cloudflare: MockServer::start().await,
            resend: MockServer::start().await,
            google: MockServer::start().await,
            storage: fake::Project::default(),
        };
        for (index, zone) in ZONES.iter().enumerate() {
            let id = format!("z{index}");
            Mock::given(method("GET"))
                .and(path("/zones"))
                .and(query_param("name", *zone))
                .respond_with(cloudflare(json!([{ "id": id, "name": zone }])))
                .mount(&fakes.cloudflare)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/zones/{id}/dns_records")))
                .respond_with(cloudflare(json!([])))
                .mount(&fakes.cloudflare)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/domains"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "object": "list", "has_more": false, "data": [] })),
            )
            .mount(&fakes.resend)
            .await;
        for list in [
            "global/networks",
            "aggregated/addresses",
            "global/firewalls",
            "aggregated/instances",
            "aggregated/disks",
            "global/images",
            "aggregated/resourcePolicies",
            "global/snapshots",
        ] {
            Mock::given(method("GET"))
                .and(path(format!("/compute/v1/projects/{PROJECT}/{list}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
                .mount(&fakes.google)
                .await;
        }
        Mock::given(method("GET"))
            .and(path(format!(
                "/v1/projects/{PROJECT}/locations/global/workloadIdentityPools"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&fakes.google)
            .await;
        fakes
    }

    /// Returns the accounts of [`files`] against the fakes, with the tests' key.
    async fn accounts<'a>(&self, root: &'a identity::Seed<identity::Root>) -> Accounts<'a> {
        let token = || Ok(SecretString::from("token"));
        let tokens = BTreeMap::from([
            ("cloudflare", token()),
            ("google-cloud", token()),
            ("resend", token()),
        ]);
        let google = self.google.uri();
        let endpoints = Endpoints {
            cloudflare: format!("{}/", self.cloudflare.uri()),
            github: None,
            resend: format!("{}/", self.resend.uri()),
            google_cloud: google_cloud::Endpoints {
                compute: google.clone(),
                iam: format!("{google}/"),
                bigquery: google,
                credentials: Some(anonymous::Builder::new().build()),
                clients: Some(self.storage.clients(&self.google.uri()).await),
            },
        };
        Accounts::at(root, files(), tokens, endpoints).expect("the accounts")
    }
}

/// Returns a Cloudflare answer of one page holding `result`.
fn cloudflare(result: Json) -> ResponseTemplate {
    let count = result.as_array().map_or(0, Vec::len);
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
        "result_info": { "page": 1, "per_page": 100, "count": count, "total_count": count,
                         "total_pages": 1 },
    }))
}

/// Returns `plan` as `deploy` prints it: each change, each note, and each requirement no
/// account holds with why.
fn render(plan: &provider::Plan, required: &Required) -> String {
    let mut text = String::new();
    for change in &plan.changes {
        text.push_str(&format!("{change}\n"));
    }
    for note in &plan.notes {
        text.push_str(&format!("note: {note}\n"));
    }
    for unmet in required.unmet([plan]) {
        let reason = plan
            .unmet
            .get(&unmet)
            .expect("an unmet requirement's reason");
        text.push_str(&format!("unmet: {unmet}: {reason}\n"));
    }
    text
}

// What `development` requires of accounts that hold nothing plans the objects the locket's
// accounts held: in each zone the mail records `exeter` requires, and an address record of each
// of its names, waiting on its address; the Resend domain and the records Resend lists of it,
// waiting on the domain; in the project the locket's network, each cloud host's address and
// firewall rule, `exeter`'s snapshot schedule, and the pool, provider and bucket of `dev`'s
// bucket `backup`, placed in the region of the project's first cloud host. The instances are the
// driver's. The ports of `dev`, whose machine no account holds, are the one requirement no
// account satisfies.
#[tokio::test(flavor = "multi_thread")]
async fn the_development_locket_plans_its_objects() {
    let fakes = Fakes::empty().await;
    let root = root();
    let accounts = fakes.accounts(&root).await;
    let required = development();
    let plan = accounts.plan(&required).await.expect("a plan");
    let id = required.locket.id.to_z32();
    let rendered = render(&plan, &required).replace(&id, "<id>");
    expect![[r#"
        + cloudflare/dylan-jude.com/dns_record/MX/dylan-jude.com
            content: mail.dylan-jude.com
            priority: 10
            proxied: false
            ttl: 1
            from exeter
        + cloudflare/dylan-jude.com/dns_record/TXT/dylan-jude.com
            content: v=spf1 mx -all
            proxied: false
            ttl: 1
            from exeter
        + cloudflare/dylan-jude.com/dns_record/TXT/_dmarc.dylan-jude.com
            content: v=DMARC1; p=quarantine; rua=mailto:dyl@dylan-jude.com
            proxied: false
            ttl: 1
            from exeter
        + cloudflare/dylan-jude.com/dns_record/A/hello.dylan-jude.com
            waits on google-cloud/esther-516506/address/australia-southeast1/exeter
        + cloudflare/dylan-jude.com/dns_record/A/mail.dylan-jude.com
            waits on google-cloud/esther-516506/address/australia-southeast1/exeter
        + cloudflare/dylan-jude.com/dns_record/TXT/resend._domainkey.dylan-jude.com
            waits on resend/dylan-jude/domain/dylan-jude.com
        + cloudflare/dylan-jude.com/dns_record/MX/send.dylan-jude.com
            waits on resend/dylan-jude/domain/dylan-jude.com
        + cloudflare/dylan-jude.com/dns_record/TXT/send.dylan-jude.com
            waits on resend/dylan-jude/domain/dylan-jude.com
        + google-cloud/esther-516506/network/development
            autoCreateSubnetworks: true
            mtu: 1500
        + google-cloud/esther-516506/address/australia-southeast1/build
            addressType: EXTERNAL
            networkTier: PREMIUM
        + google-cloud/esther-516506/address/australia-southeast1/exeter
            addressType: EXTERNAL
            networkTier: PREMIUM
        + google-cloud/esther-516506/firewall/build
            allowed: ["udp:23566"]
            sourceRanges: ["0.0.0.0/0"]
            targetTags: ["development-build"]
        + google-cloud/esther-516506/firewall/exeter
            allowed: ["tcp:25","tcp:443","tcp:465","tcp:993","udp:23566","udp:443"]
            sourceRanges: ["0.0.0.0/0"]
            targetTags: ["development-exeter"]
        + google-cloud/esther-516506/pool/locket-development
            disabled: false
        + google-cloud/esther-516506/provider/dev/backup
            condition: assertion.sub == 'dev-backup'
            disabled: false
            issuer: https://locket.invalid
            jwks: {"keys":[{"alg":"ES256","crv":"P-256","kid":"dev-backup","kty":"EC","use":"sig","x":"WbiQ1MWgXT3Z73-sFF2sDvCfc81vk_ZLVswaHIFzBHo","y":"aFMBWsQoX-PTftGWvG50nDV0PfL4e4EkeyLTHuUjZKY"}]}
        + google-cloud/esther-516506/host_bucket/dev/backup
            location: AUSTRALIA-SOUTHEAST1
            members: ["principal://iam.googleapis.com/projects/655223258506/locations/global/workloadIdentityPools/locket-development/subject/dev-backup"]
            softDelete: 7776000
        + google-cloud/esther-516506/snapshots/exeter
            hoursInCycle: 24
            maxRetentionDays: 14
            region: australia-southeast1
        + resend/dylan-jude/domain/dylan-jude.com
            records: []
            region: ap-northeast-1
            status: verified
        unmet: ports of `dev`: the machine of `dev` is not of kind `google-cloud`
    "#]].assert_eq(&rendered);
}

// A name no declared zone holds is left out of what the plan satisfies, which `deploy` refuses
// naming the requirement, and the plan says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_in_no_zone_is_unmet() {
    let fakes = Fakes::empty().await;
    let root = root();
    let accounts = fakes.accounts(&root).await;
    let mut required = development();
    let exeter = required.hosts.get_mut(&name("exeter")).expect("exeter");
    let outside: provider::DomainName = "mail.example.org".parse().expect("a name");
    exeter.requirements.names.insert(outside.clone());
    let plan = accounts.plan(&required).await.expect("a plan");
    let unmet = required.unmet([&plan]);
    let name = Requirement::Name {
        host: name("exeter"),
        name: outside,
    };
    assert!(unmet.contains(&name), "{unmet:?}");
    let reason = plan.unmet.get(&name).expect("why it is unmet");
    assert_eq!(reason.downcast_ref::<Unmet>(), Some(&Unmet::Outside));
}

// Two hosts requiring one name is refused before any account is read.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_two_hosts_require_is_refused() {
    let fakes = Fakes::empty().await;
    let root = root();
    let accounts = fakes.accounts(&root).await;
    let mut required = development();
    let build = required.hosts.get_mut(&name("build")).expect("build");
    build
        .requirements
        .names
        .insert("mail.dylan-jude.com".parse().expect("a name"));
    let refused = accounts.plan(&required).await.expect_err("refused");
    assert!(
        matches!(refused, provider::Error::Refused { .. }),
        "{refused:?}"
    );
}

// A declared record at a key another locket's mark holds is refused, naming that locket, and
// every other object is planned.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_another_locket_marks_is_refused_and_the_rest_planned() {
    let fakes = Fakes::empty().await;
    let root = root();
    let other = root.child(&name("other")).id().to_z32();
    let held = json!([{
        "id": "r9", "type": "TXT", "name": "012.dev", "content": "theirs", "ttl": 1,
        "proxied": false, "comment": crate::mark::locket(&other),
    }]);
    Mock::given(method("GET"))
        .and(path("/zones/z0/dns_records"))
        .respond_with(cloudflare(held))
        .with_priority(1)
        .mount(&fakes.cloudflare)
        .await;
    let accounts = fakes.accounts(&root).await;
    let mut required = test_utils::required(&root, "development");
    let records = requirements(json!({
        "records": [
            { "name": "012.dev", "type": "TXT", "value": "hello" },
            { "name": "www.012.dev", "type": "TXT", "value": "hello" },
        ],
    }));
    host(&root, &mut required, "mail", "aarch64-linux", None, records);
    let plan = accounts.plan(&required).await.expect("a plan");
    let [refused] = &plan.refused[..] else {
        panic!("one object refused: {:?}", plan.refused);
    };
    assert_eq!(refused.object, "cloudflare/012.dev/dns_record/TXT/012.dev");
    assert!(
        matches!(&refused.reason, provider::Reason::Foreign { owner } if *owner == other),
        "{:?}",
        refused.reason
    );
    let records: Vec<_> = (plan.changes.iter())
        .filter(|change| change.object.starts_with("cloudflare/012.dev/"))
        .map(|change| (change.action, change.object.as_str()))
        .collect();
    assert_eq!(
        records,
        [(
            provider::Action::Create,
            "cloudflare/012.dev/dns_record/TXT/www.012.dev"
        )]
    );
}

// An apply makes each change the owner saw that the accounts, read again, still plan, reporting
// it with the id its account gave it, reports a change they no longer plan as left, and makes
// no change the owner did not see.
#[tokio::test(flavor = "multi_thread")]
async fn an_apply_makes_what_is_still_planned() {
    let fakes = Fakes::empty().await;
    let root = root();
    let accounts = fakes.accounts(&root).await;
    let mut required = test_utils::required(&root, "development");
    let records = requirements(json!({
        "records": [{ "name": "012.dev", "type": "TXT", "value": "hello" }],
    }));
    host(&root, &mut required, "mail", "aarch64-linux", None, records);
    let mut stale = accounts.plan(&required).await.expect("a plan");
    stale
        .changes
        .retain(|change| change.object.starts_with("cloudflare/012.dev/"));
    stale.changes.push(provider::Change {
        action: provider::Action::Create,
        object: String::from("cloudflare/012.dev/dns_record/TXT/012.dev gone"),
        differences: Vec::new(),
    });
    Mock::given(method("POST"))
        .and(path("/zones/z0/dns_records"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "errors": [], "messages": [],
            "result": { "id": "r1", "type": "TXT", "name": "012.dev", "content": "hello",
                        "ttl": 1, "proxied": false,
                        "comment": crate::mark::host(&required.locket.id.to_z32(), "mail") },
        })))
        .expect(1)
        .mount(&fakes.cloudflare)
        .await;
    let mut reports = Vec::new();
    accounts
        .apply(&required, &stale, &mut |change, outcome| {
            let outcome = match outcome {
                Outcome::Done(id) => Ok(id.clone()),
                Outcome::Left(_) => Err("left"),
                Outcome::Failed(_) => Err("failed"),
            };
            reports.push((change.object.clone(), outcome));
        })
        .await
        .expect("applied");
    reports.sort();
    let record = |key: &str| format!("cloudflare/012.dev/dns_record/TXT/012.dev{key}");
    assert_eq!(
        reports,
        [
            (record(""), Ok(Some(String::from("r1")))),
            (record(" gone"), Err("left")),
        ]
    );
}
