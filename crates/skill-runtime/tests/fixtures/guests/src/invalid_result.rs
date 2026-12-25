#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        r#"{"ok":"yes"}"#.to_string()
    }
}

export!(Component);
