#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        loop {
            core::hint::spin_loop();
        }
    }
}

export!(Component);
