//! What nix asks of the cache beyond narinfos, NARs and `nix-cache-info`.

use cache::{Cache, Request};
use expect_test::expect;

use super::{Nix, Source, render};

/// Returns whether `request` names `nix-cache-info`, a narinfo or a NAR.
fn served(request: &Request) -> bool {
    let path = request.target.split('?').next().unwrap_or_default();
    let named = |name: &str| !name.is_empty() && !name.contains('/');
    path == "/nix-cache-info"
        || path
            .strip_prefix('/')
            .and_then(|path| path.strip_suffix(".narinfo"))
            .is_some_and(named)
        || path.strip_prefix("/nar/").is_some_and(named)
}

#[tokio::test(flavor = "multi_thread")]
async fn nix_publishes_and_substitutes_paths_and_derivations_outputs_through_narinfos_and_nars_alone()
 {
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let url = format!("{}?compression=none", cache.url());
    let trusted = format!("{}?trusted=1", cache.url());
    assert!(source.copy(&url, &[&source.c]).await.success);
    let published = cache.take_requests();

    let by_path = Nix::new();
    let store = by_path.store();
    let ran = by_path
        .run(&[
            "build",
            "--store",
            &store,
            "--no-link",
            "--substituters",
            &trusted,
            &source.c,
        ])
        .await;
    assert!(ran.success);
    let substituted = cache.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<a>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 368
        GET /<b>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 402
        GET /<c>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 402
        GET /nar/<nar of a>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 120
        GET /nar/<nar of b>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 160
        GET /nar/<nar of c>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 160
    "#]].assert_eq(&render(&substituted, &source.labels(&cache)));

    let by_derivation = Nix::new();
    let (store, file) = (by_derivation.store(), by_derivation.path("closure.nix"));
    let ran = by_derivation
        .run(&[
            "build",
            "--store",
            &store,
            "--impure",
            "--no-link",
            "--max-jobs",
            "0",
            "--substituters",
            &trusted,
            "--file",
            &file,
            "c",
        ])
        .await;
    assert!(
        ran.success,
        "the derivation's outputs are substituted, not built"
    );
    let realised = cache.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<a>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 368
        GET /<b>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 402
        GET /<c>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 402
        GET /nar/<nar of a>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 120
        GET /nar/<nar of b>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 160
        GET /nar/<nar of c>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 160
    "#]].assert_eq(&render(&realised, &source.labels(&cache)));

    let other: Vec<&Request> = [&published, &substituted, &realised]
        .into_iter()
        .flatten()
        .filter(|request| !served(request))
        .collect();
    assert_eq!(other, Vec::<&Request>::new(), "nix asks for nothing else");
}
