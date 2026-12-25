#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        for _ in 0..65 {
            let _ = buddy::skill::apps::open_app("notes");
        }
        r#"{"ok":true}"#.to_string()
    }
}

export!(Component);
