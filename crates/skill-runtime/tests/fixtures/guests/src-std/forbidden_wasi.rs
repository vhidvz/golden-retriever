// Built for wasm32-wasip2 with std (the normal Rust component target). std's component startup
// imports WASI Preview 2 interfaces; the runtime must refuse those imports.
wit_bindgen::generate!({ path: "wit", world: "run" });

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        r#"{"ok":true}"#.to_string()
    }
}

export!(Component);
