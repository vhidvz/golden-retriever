#![no_std]
include!("common.rs");

#[inline(never)]
fn recurse(n: u32) -> u32 {
    if n == 0 {
        0
    } else {
        core::hint::black_box(recurse(n.wrapping_add(1))).wrapping_add(1)
    }
}

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let _ = recurse(1);
        r#"{"ok":true}"#.to_string()
    }
}

export!(Component);
