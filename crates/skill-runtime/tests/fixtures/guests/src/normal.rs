#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let _ = buddy::skill::notify::notify("hello from skill");
        r#"{"ok":true,"message":{"en":"Done","fa":"انجام شد"},"data":"result"}"#.to_string()
    }
}

export!(Component);
