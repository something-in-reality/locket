//! A second, empty store substituting from the cache: which options admit an unsigned path, as
//! root and as a user, and how a missing path and a missing NAR end.

use std::fmt::Write as _;

use cache::{Cache, Narinfo};
use expect_test::expect;
use hyper::{Method, StatusCode};

use super::{Nix, Ran, Source, hash, position, render};

/// Builds the closure and publishes `b`, with `a`, uncompressed.
async fn published() -> (Source, Cache) {
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let url = format!("{}?compression=none", cache.url());
    assert!(source.copy(&url, &[&source.b]).await.success);
    cache.take_requests();
    (source, cache)
}

/// Runs `args` with `{store}` replaced by `store` and `{url}` by `url`.
async fn run(nix: &Nix, store: &str, url: &str, args: &[&str]) -> Ran {
    let args: Vec<String> = args
        .iter()
        .map(|arg| arg.replace("{store}", store).replace("{url}", url))
        .collect();
    nix.run(&args.iter().map(String::as_str).collect::<Vec<_>>())
        .await
}

/// Writes whether `ran` substituted `path` with the contents `source` holds.
fn outcome(source: &Source, nix: &Nix, path: &str, ran: &Ran) -> &'static str {
    match (ran.success, nix.read(path)) {
        (true, read @ Some(_)) if read == source.nix.read(path) => "substituted",
        (true, _) => "succeeded without the path",
        (false, _) => "refused",
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn root_substitutes_an_unsigned_path_under_require_sigs_false_or_a_trusted_substituter() {
    let (source, cache) = published().await;
    let mut matrix = String::new();
    for args in [
        &[
            "build",
            "--store",
            "{store}",
            "--no-link",
            "--substituters",
            "{url}",
        ][..],
        &[
            "build",
            "--store",
            "{store}",
            "--no-link",
            "--substituters",
            "{url}",
            "--option",
            "require-sigs",
            "false",
        ],
        &[
            "build",
            "--store",
            "{store}",
            "--no-link",
            "--substituters",
            "{url}?trusted=1",
        ],
        &["copy", "--store", "{store}", "--from", "{url}"],
        &[
            "copy",
            "--store",
            "{store}",
            "--from",
            "{url}",
            "--no-check-sigs",
        ],
        &["copy", "--store", "{store}", "--from", "{url}?trusted=1"],
    ] {
        let nix = Nix::new();
        let mut args = args.to_vec();
        args.push(&source.b);
        let ran = run(&nix, &nix.store(), &cache.url(), &args).await;
        let shown = args[..args.len() - 1].join(" ");
        writeln!(
            matrix,
            "{}: {shown}",
            outcome(&source, &nix, &source.b, &ran)
        )
        .expect("a string");
    }
    print!("{matrix}");
    expect![[r#"
        refused: build --store {store} --no-link --substituters {url}
        substituted: build --store {store} --no-link --substituters {url} --option require-sigs false
        substituted: build --store {store} --no-link --substituters {url}?trusted=1
        refused: copy --store {store} --from {url}
        substituted: copy --store {store} --from {url} --no-check-sigs
        refused: copy --store {store} --from {url}?trusted=1
    "#]].assert_eq(&matrix);
    assert!(
        cache
            .narinfos()
            .values()
            .all(|text| !text.contains("Sig: "))
    );
}

/// Substitutes `b` into a new store through its daemon, configured with `options`, as a client
/// passing `args`; returns a line of whether the daemon trusts the client and the outcome.
async fn through_daemon(
    source: &Source,
    url: &str,
    options: &[(&str, &str)],
    args: &[&str],
) -> String {
    let nix = Nix::new();
    let options: Vec<(&str, String)> = options
        .iter()
        .map(|(name, value)| (*name, value.replace("{url}", url)))
        .collect();
    let configured: Vec<(&str, &str)> = options
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let _daemon = nix.daemon(&configured).await;
    let store = format!("unix://{}", nix.socket());
    let info = run(&nix, &store, url, &["store", "info", "--store", "{store}"]).await;
    assert!(info.success);
    let trust = [&info.stdout, &info.stderr]
        .into_iter()
        .find_map(|text| text.lines().find_map(|line| line.strip_prefix("Trusted: ")))
        .expect("the daemon states its trust");
    let mut all = vec!["build", "--store", "{store}", "--no-link"];
    all.extend(args);
    all.push(&source.b);
    let ran = run(&nix, &store, url, &all).await;
    let options: Vec<String> = options
        .iter()
        .map(|(name, value)| format!("{name} = {}", value.replace(url, "{url}")))
        .collect();
    format!(
        "{}: trusted {trust}, daemon [{}] client [{}]",
        outcome(source, &nix, &source.b, &ran),
        options.join("; "),
        args.join(" ")
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_substitutes_an_unsigned_path_only_from_a_substituter_the_daemon_trusts() {
    let (source, cache) = published().await;
    let mut matrix = String::new();
    for (options, args) in [
        (&[][..], &["--substituters", "{url}"][..]),
        (&[], &["--substituters", "{url}?trusted=1"]),
        (
            &[],
            &[
                "--substituters",
                "{url}",
                "--option",
                "require-sigs",
                "false",
            ],
        ),
        (
            &[("trusted-substituters", "{url}")],
            &["--substituters", "{url}"],
        ),
        (
            &[("trusted-substituters", "{url}?trusted=1")],
            &["--substituters", "{url}?trusted=1"],
        ),
        (&[("substituters", "{url}")], &[]),
        (&[("substituters", "{url}"), ("require-sigs", "false")], &[]),
        (&[("substituters", "{url}?trusted=1")], &[]),
    ] {
        let line = through_daemon(&source, &cache.url(), options, args).await;
        writeln!(matrix, "{line}").expect("a string");
    }
    print!("{matrix}");
    expect![[r#"
        refused: trusted 0, daemon [] client [--substituters {url}]
        refused: trusted 0, daemon [] client [--substituters {url}?trusted=1]
        refused: trusted 0, daemon [] client [--substituters {url} --option require-sigs false]
        refused: trusted 0, daemon [trusted-substituters = {url}] client [--substituters {url}]
        substituted: trusted 0, daemon [trusted-substituters = {url}?trusted=1] client [--substituters {url}?trusted=1]
        refused: trusted 0, daemon [substituters = {url}] client []
        substituted: trusted 0, daemon [substituters = {url}; require-sigs = false] client []
        substituted: trusted 0, daemon [substituters = {url}?trusted=1] client []
    "#]].assert_eq(&matrix);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trusted_user_of_the_daemon_substitutes_under_the_options_root_does() {
    let (source, cache) = published().await;
    let mut matrix = String::new();
    for args in [
        &["--substituters", "{url}"][..],
        &[
            "--substituters",
            "{url}",
            "--option",
            "require-sigs",
            "false",
        ],
        &["--substituters", "{url}?trusted=1"],
    ] {
        let line = through_daemon(&source, &cache.url(), &[("trusted-users", "*")], args).await;
        writeln!(matrix, "{line}").expect("a string");
    }
    print!("{matrix}");
    expect![[r#"
        refused: trusted 1, daemon [trusted-users = *] client [--substituters {url}]
        refused: trusted 1, daemon [trusted-users = *] client [--substituters {url} --option require-sigs false]
        substituted: trusted 1, daemon [trusted-users = *] client [--substituters {url}?trusted=1]
    "#]].assert_eq(&matrix);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_narinfo_found_missing_is_not_asked_for_again_within_narinfo_cache_negative_ttl() {
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let nix = Nix::new();
    let store = nix.store();
    let trusted = format!("{}?trusted=1", cache.url());
    let substitute = [
        "build",
        "--store",
        &store,
        "--no-link",
        "--substituters",
        &trusted,
    ];
    let target = format!("/{}.narinfo", hash(&source.b));

    let ran = nix
        .run(&[&substitute[..], &[source.b.as_str()]].concat())
        .await;
    assert!(!ran.success);
    let missing = cache.take_requests();
    assert_eq!(
        missing[position(&missing, &Method::GET, &target)].status,
        StatusCode::NOT_FOUND
    );

    let url = format!("{}?compression=none", cache.url());
    assert!(source.copy(&url, &[&source.b]).await.success);
    cache.take_requests();
    let ran = nix
        .run(&[&substitute[..], &[source.b.as_str()]].concat())
        .await;
    assert!(!ran.success);
    let remembered = cache.take_requests();
    assert!(
        remembered.iter().all(|request| request.target != target),
        "{remembered:?}"
    );

    let unremembered = [
        "--option",
        "narinfo-cache-negative-ttl",
        "0",
        source.b.as_str(),
    ];
    let ran = nix
        .run(&[&substitute[..], &unremembered[..]].concat())
        .await;
    assert!(ran.success);
    assert_eq!(nix.read(&source.b), source.nix.read(&source.b));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_the_cache_lacks_is_answered_not_found_and_nix_builds_it_itself() {
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let nix = Nix::new();
    let (store, file) = (nix.store(), nix.path("closure.nix"));
    let trusted = format!("{}?trusted=1", cache.url());
    let ran = nix
        .run(&[
            "build",
            "--store",
            &store,
            "--impure",
            "--no-link",
            "--print-out-paths",
            "--substituters",
            &trusted,
            "--file",
            &file,
            "a",
        ])
        .await;
    assert!(ran.success);
    assert_eq!(ran.stdout.trim(), source.a);
    let requests = cache.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<a>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
    "#]].assert_eq(&render(&requests, &source.labels(&cache)));
    assert!(requests.iter().any(|request| {
        request.target == format!("/{}.narinfo", hash(&source.a))
            && request.status == StatusCode::NOT_FOUND
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_narinfo_whose_nar_is_missing_fails_the_substitution() {
    let (source, cache) = published().await;
    let narinfo = cache.narinfos()[&hash(&source.b)]
        .parse::<Narinfo>()
        .expect("a narinfo");
    assert!(cache.remove_nar(&narinfo.nar).is_some());
    let nix = Nix::new();
    let store = nix.store();
    let trusted = format!("{}?trusted=1", cache.url());
    let ran = nix
        .run(&[
            "build",
            "--store",
            &store,
            "--no-link",
            "--substituters",
            &trusted,
            &source.b,
        ])
        .await;
    assert!(!ran.success);
    assert_eq!(nix.read(&source.b), None);
    let requests = cache.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<a>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 368
        GET /<b>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 402
        GET /nar/<nar of a>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 120
        GET /nar/<nar of b>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
    "#]].assert_eq(&render(&requests, &source.labels(&cache)));
    assert!(requests.iter().any(|request| {
        request.method == Method::GET
            && request.target == format!("/nar/{}", narinfo.nar)
            && request.status == StatusCode::NOT_FOUND
    }));
}
