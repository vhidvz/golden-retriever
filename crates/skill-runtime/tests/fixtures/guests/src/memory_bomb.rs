#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let _ = core::arch::wasm32::memory_grow(0, 1024);
        r#"{"ok":true}"#.to_string()
    }
}

export!(Component);
