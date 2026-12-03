//! Loads the built component into the runtime a locket host runs it in, and requests its page.

use app::test_utils::Runtime;

/// Loads the component the build left at `COMPONENT`.
fn site() -> Runtime {
    Runtime::load(env!("COMPONENT")).expect("the component loads")
}

// `/` answers with the page, `HEAD /` with its headers alone, another method with 405 and another
// path with 404.
#[tokio::test]
async fn serves_its_page() {
    let site = site();
    let page = site.get("/").await.expect("an answer");
    assert_eq!(page.status(), 200);
    assert_eq!(page.headers()["content-type"], "text/html; charset=utf-8");
    let text = std::str::from_utf8(page.body()).expect("utf-8");
    assert!(text.contains("<h1>app-template</h1>"), "{text}");

    let head = site.head("/").await.expect("an answer");
    assert_eq!(head.status(), 200);
    assert!(head.body().is_empty());
    let post = site.send(
        http::Request::post("/")
            .body(Default::default())
            .expect("a request"),
    );
    assert_eq!(post.await.expect("an answer").status(), 405);
    assert_eq!(site.get("/missing").await.expect("an answer").status(), 404);
}

// The component reaches nothing beyond WASI: it exports the handler and imports only `wasi:`.
#[test]
fn imports_only_wasi() {
    let world = site().world().clone();
    assert!(
        world
            .exports()
            .any(|export| export.starts_with("wasi:http/handler@0.3"))
    );
    assert!(
        world.imports().all(|import| import.starts_with("wasi:")),
        "{world:?}"
    );
}
