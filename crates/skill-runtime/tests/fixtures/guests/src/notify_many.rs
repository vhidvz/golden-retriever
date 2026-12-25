#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        for _ in 0..9 {
            let _ = buddy::skill::notify::notify("x");
        }
        r#"{"ok":true}"#.to_string()
    }
}

export!(Component);
