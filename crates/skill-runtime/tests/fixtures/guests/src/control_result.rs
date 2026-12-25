#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        r#"{"ok":true,"message":{"en":"\u001b[31mDone\u001b[0m","fa":"انجام شد"},"data":"a\u0007b\u001b[2Jc"}"#.to_string()
    }
}

export!(Component);
