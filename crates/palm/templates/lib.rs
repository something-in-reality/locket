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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_answers() {
        // arrange
        let request = Vec::new();
        // act
        let response = <App as Guest>::handle(request);
        // assert
        assert!(!response.is_empty());
    }
}
