pub use symbioted::client::Session;

// Single-threaded WebAssembly bridge. JS copies a bounded JSON request into
// Rust-owned memory and copies the response out before the next operation.
#[cfg(all(target_arch = "wasm32", feature = "nexus"))]
mod nexus;

#[cfg(all(target_arch = "wasm32", not(feature = "nexus")))]
mod wasm {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use symbioted::protocol::MAX_FRAME;

    thread_local! {
        static STATE: RefCell<Session> = RefCell::default();
        static BUFFER: RefCell<Vec<u8>> = RefCell::default();
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn reserve(len: usize) -> *mut u8 {
        if len > MAX_FRAME * 3 {
            return std::ptr::null_mut();
        }
        BUFFER.with_borrow_mut(|b| {
            b.resize(len, 0);
            b.as_mut_ptr()
        })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn process() -> usize {
        BUFFER.with_borrow_mut(|b| {
            let result = STATE.with_borrow_mut(|s| s.handle(serde_json::from_slice(b)?));
            *b = result
                .unwrap_or_else(|_| json!({"error":true}))
                .to_string()
                .into_bytes();
            b.len()
        })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn output() -> *const u8 {
        BUFFER.with_borrow(|b| b.as_ptr())
    }
}
