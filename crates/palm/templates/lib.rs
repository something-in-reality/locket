//! __NAME__ — pure logic behind the world declared in wit/.

wit_bindgen::generate!({
    path: "wit",
    world: "app",
});

struct App;

impl Guest for App {
    fn hello() -> String {
        "hello from __NAME__".to_string()
    }
}

export!(App);
