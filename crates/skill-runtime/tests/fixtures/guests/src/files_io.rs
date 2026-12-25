#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let Ok(read) = buddy::skill::files::read_file("notes.txt") else {
            return r#"{"ok":false,"code":"read_failed"}"#.to_string();
        };
        let _ = buddy::skill::files::write_file("copy.txt", &read.contents);
        r#"{"ok":true,"data":"copied"}"#.to_string()
    }
}

export!(Component);
