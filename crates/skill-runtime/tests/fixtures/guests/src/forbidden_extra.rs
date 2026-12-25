#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let _ = evil::extra::ping::ping();
        r#"{"ok":true}"#.to_string()
    }
}

export!(Component);
