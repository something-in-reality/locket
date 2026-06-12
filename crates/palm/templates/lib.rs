//! __NAME__ — pure logic behind the world declared in wit/.

wit_bindgen::generate!({
    path: "wit",
    world: "app",
});

struct App;

impl Guest for App {
    fn handle(request: Vec<u8>) -> Vec<u8> {
        let _ = request;
        b"hello from __NAME__".to_vec()
    }
}

export!(App);
