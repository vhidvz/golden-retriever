// Shared no_std guest support: a bump allocator small enough for fixtures, the canonical ABI
// realloc export that wasm32-wasip2's component linker expects, and the WIT bindings.

extern crate alloc;

use alloc::string::{String, ToString};
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicUsize, Ordering};

const HEAP_SIZE: usize = 512 * 1024;
static mut HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Bump;

unsafe impl GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut current = NEXT.load(Ordering::Relaxed);
        loop {
            let aligned = (current + layout.align() - 1) & !(layout.align() - 1);
            let Some(end) = aligned.checked_add(layout.size()) else {
                return core::ptr::null_mut();
            };
            if end > HEAP_SIZE {
                return core::ptr::null_mut();
            }
            match NEXT.compare_exchange_weak(current, end, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return core::ptr::addr_of_mut!(HEAP).cast::<u8>().add(aligned),
                Err(next) => current = next,
            }
        }
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOCATOR: Bump = Bump;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cabi_realloc(old_ptr: *mut u8, old_len: usize, align: usize, new_len: usize) -> *mut u8 {
    unsafe {
        if old_len == 0 {
            if new_len == 0 {
                return align as *mut u8;
            }
            let layout = core::alloc::Layout::from_size_align_unchecked(new_len, align);
            return alloc::alloc::alloc(layout);
        }
        let layout = core::alloc::Layout::from_size_align_unchecked(old_len, align);
        alloc::alloc::realloc(old_ptr, layout, new_len)
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    loop {}
}

wit_bindgen::generate!({ path: "wit", world: "run" });
