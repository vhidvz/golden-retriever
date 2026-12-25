#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let mut out = String::from(r#"{"ok":true,"data":""#);
        for _ in 0..2_000 {
            out.push('a');
        }
        out.push_str("\"}");
        out
    }
}

export!(Component);
