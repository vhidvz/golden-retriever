#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let mut big = String::new();
        for _ in 0..65_537 {
            big.push('a');
        }
        let _ = buddy::skill::files::write_file("big.txt", &big);
        r#"{"ok":true}"#.to_string()
    }
}

export!(Component);
