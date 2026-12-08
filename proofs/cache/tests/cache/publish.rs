//! `nix copy --to` the cache: the requests, the narinfo, a second copy, and a closure.

use cache::{Cache, Narinfo, Request};
use expect_test::expect;
use hyper::Method;

use super::{Nix, Source, hash, position, render};

/// Asserts that nix asked for the cache's info first, then for each of `paths` checked its
/// narinfo, then its NAR, put the NAR, and put the narinfo after its references' narinfos.
fn assert_published(requests: &[Request], cache: &Cache, paths: &[&String]) {
    let info = position(requests, &Method::GET, "/nix-cache-info");
    assert_eq!(info, 0, "the cache's info is read first");
    let narinfos = cache.narinfos();
    let mut written = Vec::new();
    for path in paths {
        let hash = hash(path);
        let narinfo = narinfos[&hash].parse::<Narinfo>().expect("a narinfo");
        let (narinfo_target, nar_target) =
            (format!("/{hash}.narinfo"), format!("/nar/{}", narinfo.nar));
        let steps = [
            position(requests, &Method::GET, &narinfo_target),
            position(requests, &Method::HEAD, &nar_target),
            position(requests, &Method::PUT, &nar_target),
            position(requests, &Method::PUT, &narinfo_target),
        ];
        assert!(info < steps[0] && steps.is_sorted(), "{path}: {steps:?}");
        written.push(steps[3]);
    }
    assert!(
        written.is_sorted(),
        "a reference's narinfo is put before its referrer's"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nix_copy_puts_each_nar_then_its_narinfo_and_compression_none_keeps_the_nar_as_nix_made_it()
{
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let url = format!("{}?compression=none", cache.url());
    assert!(source.copy(&url, &[&source.b]).await.success);
    let requests = cache.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<a>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        GET /<b>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        HEAD /nar/<nar of a>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        HEAD /nar/<nar of b>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        PUT /nar/<nar of a>.nar HTTP/1.1 [accept=*/*; content-length=120; content-type=application/x-nix-nar] 120 -> 200 0
        PUT /nar/<nar of b>.nar HTTP/1.1 [accept=*/*; content-length=160; content-type=application/x-nix-nar] 160 -> 200 0
        PUT /<a>.narinfo HTTP/1.1 [accept=*/*; content-length=368; content-type=text/x-nix-narinfo] 368 -> 200 0
        PUT /<b>.narinfo HTTP/1.1 [accept=*/*; content-length=402; content-type=text/x-nix-narinfo] 402 -> 200 0
    "#]].assert_eq(&render(&requests, &source.labels(&cache)));
    assert_published(&requests, &cache, &[&source.a, &source.b]);
    for text in cache.narinfos().values() {
        let field = |key| Narinfo::fields(text).find_map(|(k, value)| (k == key).then_some(value));
        assert_eq!(field("Compression"), Some("none"));
        assert_eq!(field("FileHash"), field("NarHash"));
        assert_eq!(field("FileSize"), field("NarSize"));
    }

    let compressed = Cache::start().await.expect("the cache");
    assert!(source.copy(&compressed.url(), &[&source.b]).await.success);
    let requests = compressed.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<a>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        GET /<b>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        HEAD /nar/<nar of a>.nar.xz HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        HEAD /nar/<nar of b>.nar.xz HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        PUT /nar/<nar of a>.nar.xz HTTP/1.1 [accept=*/*; content-length=124; content-type=application/x-nix-nar] 124 -> 200 0
        PUT /nar/<nar of b>.nar.xz HTTP/1.1 [accept=*/*; content-length=172; content-type=application/x-nix-nar] 172 -> 200 0
        PUT /<a>.narinfo HTTP/1.1 [accept=*/*; content-length=369; content-type=text/x-nix-narinfo] 369 -> 200 0
        PUT /<b>.narinfo HTTP/1.1 [accept=*/*; content-length=403; content-type=text/x-nix-narinfo] 403 -> 200 0
    "#]].assert_eq(&render(&requests, &source.labels(&compressed)));
    let text = &compressed.narinfos()[&hash(&source.b)];
    assert!(text.contains("Compression: xz\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_narinfos_store_path_is_its_key_its_url_names_its_nar_and_its_file_size_is_the_nars_size()
{
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let url = format!("{}?compression=none", cache.url());
    assert!(source.copy(&url, &[&source.b]).await.success);
    let requests = cache.take_requests();
    let narinfos = cache.narinfos();
    assert_eq!(narinfos.len(), 2);
    for (key, text) in &narinfos {
        let narinfo = text.parse::<Narinfo>().expect("a narinfo");
        assert_eq!(&narinfo.hash, key);
        let put = position(&requests, &Method::PUT, &format!("/nar/{}", narinfo.nar));
        assert_eq!(requests[put].body as u64, narinfo.size);
        assert_eq!(cache.nars()[&narinfo.nar].len() as u64, narinfo.size);
    }
    let mut written = narinfos[&hash(&source.b)].clone();
    for (hash, label) in source.labels(&cache) {
        written = written.replace(&hash, &label);
    }
    expect![[r#"
        StorePath: /nix/store/<b>-b
        URL: nar/<nar of b>.nar
        Compression: none
        FileHash: sha256:<nar of b>
        FileSize: 160
        NarHash: sha256:<nar of b>
        NarSize: 160
        References: <a>-a
        Deriver: <drv of b>-b.drv
    "#]]
    .assert_eq(&written);
}

#[tokio::test(flavor = "multi_thread")]
async fn publishing_a_path_twice_sends_no_nar_the_second_time() {
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let url = format!("{}?compression=none", cache.url());
    assert!(source.copy(&url, &[&source.b]).await.success);
    let (narinfos, nars) = (cache.narinfos(), cache.nars());
    let first = cache.take_requests();
    assert!(first.iter().any(|request| request.method == Method::PUT));

    // nix remembers in its cache of narinfos what it put, and asks the cache nothing.
    assert!(source.copy(&url, &[&source.b]).await.success);
    assert_eq!(cache.take_requests(), []);

    // A nix that remembers nothing finds each narinfo, and puts nothing.
    source.nix.forget();
    assert!(source.copy(&url, &[&source.b]).await.success);
    let asked = cache.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<a>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 368
        GET /<b>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 402
    "#]].assert_eq(&render(&asked, &source.labels(&cache)));
    assert!(asked.iter().all(|request| request.method != Method::PUT));
    assert_eq!((cache.narinfos(), cache.nars()), (narinfos, nars));
}

#[tokio::test(flavor = "multi_thread")]
async fn nix_copy_of_a_closure_puts_each_path_once_and_a_references_narinfo_before_its_referrers() {
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let url = format!("{}?compression=none", cache.url());
    assert!(source.copy(&url, &[&source.c]).await.success);
    let requests = cache.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<a>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        GET /<b>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        GET /<c>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        HEAD /nar/<nar of a>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        HEAD /nar/<nar of b>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        HEAD /nar/<nar of c>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        PUT /nar/<nar of a>.nar HTTP/1.1 [accept=*/*; content-length=120; content-type=application/x-nix-nar] 120 -> 200 0
        PUT /nar/<nar of b>.nar HTTP/1.1 [accept=*/*; content-length=160; content-type=application/x-nix-nar] 160 -> 200 0
        PUT /nar/<nar of c>.nar HTTP/1.1 [accept=*/*; content-length=160; content-type=application/x-nix-nar] 160 -> 200 0
        PUT /<a>.narinfo HTTP/1.1 [accept=*/*; content-length=368; content-type=text/x-nix-narinfo] 368 -> 200 0
        PUT /<b>.narinfo HTTP/1.1 [accept=*/*; content-length=402; content-type=text/x-nix-narinfo] 402 -> 200 0
        PUT /<c>.narinfo HTTP/1.1 [accept=*/*; content-length=402; content-type=text/x-nix-narinfo] 402 -> 200 0
    "#]].assert_eq(&render(&requests, &source.labels(&cache)));
    assert_eq!(cache.narinfos().len(), 3);
    assert_published(&requests, &cache, &[&source.a, &source.b, &source.c]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nar_of_mebibytes_is_put_with_expect_100_continue_and_substituted_whole() {
    let source = Source::build().await;
    let cache = Cache::start().await.expect("the cache");
    let url = format!("{}?compression=none", cache.url());
    assert!(source.copy(&url, &[&source.large]).await.success);
    let requests = cache.take_requests();
    expect![[r#"
        GET /nix-cache-info HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 200 38
        GET /<large>.narinfo HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        HEAD /nar/<nar of large>.nar HTTP/1.1 [accept=*/*; accept-encoding=deflate, gzip, br, zstd] 0 -> 404 0
        PUT /nar/<nar of large>.nar HTTP/1.1 [accept=*/*; content-length=4194424; content-type=application/x-nix-nar; expect=100-continue] 4194424 -> 200 0
        PUT /<large>.narinfo HTTP/1.1 [accept=*/*; content-length=384; content-type=text/x-nix-narinfo] 384 -> 200 0
    "#]].assert_eq(&render(&requests, &source.labels(&cache)));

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
            &source.large,
        ])
        .await;
    assert!(ran.success);
    let read = nix.read(&source.large).expect("the path is substituted");
    assert_eq!(read.len(), (4 << 20) + 1);
    assert_eq!(Some(read), source.nix.read(&source.large));
}
