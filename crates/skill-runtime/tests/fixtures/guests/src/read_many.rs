#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        for _ in 0..8 {
            let _ = buddy::skill::files::read_file("notes.txt");
        }
        r#"{"ok":true,"data":"read"}"#.to_string()
    }
}

export!(Component);
