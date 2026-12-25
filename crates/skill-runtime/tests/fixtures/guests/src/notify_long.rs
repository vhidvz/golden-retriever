#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let mut message = String::new();
        for _ in 0..501 {
            message.push('a');
        }
        let _ = buddy::skill::notify::notify(&message);
        r#"{"ok":true}"#.to_string()
    }
}

export!(Component);
