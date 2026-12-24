//! WebAssembly shares the native C ABI. Only host input buffers need new exports.
pub use smart::*;

/// Allocate a zeroed buffer of exactly n bytes in linear memory.
#[no_mangle]
pub extern "C" fn smart_alloc(n: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; n].into_boxed_slice()).cast::<u8>()
}

/// # Safety
/// The caller must return a live smart_alloc buffer exactly once with its original length.
/// Results from the runtime have a separate owner and must use smart_free_str.
#[no_mangle]
pub unsafe extern "C" fn smart_dealloc(ptr: *mut u8, n: usize) {
    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, n)));
}
