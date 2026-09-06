#![allow(unsafe_code)]

use esp_idf_svc::sys::{
    MALLOC_CAP_8BIT, MALLOC_CAP_INTERNAL, MALLOC_CAP_SPIRAM, heap_caps_get_free_size,
    heap_caps_get_largest_free_block,
};

#[derive(Clone, Copy, Debug)]
pub struct MemorySnapshot {
    pub internal_free: usize,
    pub internal_largest: usize,
    pub psram_free: usize,
    pub psram_largest: usize,
}

pub fn snapshot() -> MemorySnapshot {
    let internal = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    let psram = MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT;
    // SAFETY: These ESP-IDF queries have no pointer arguments and only inspect
    // the initialized heap-capability registry after `link_patches()`.
    unsafe {
        MemorySnapshot {
            internal_free: heap_caps_get_free_size(internal),
            internal_largest: heap_caps_get_largest_free_block(internal),
            psram_free: heap_caps_get_free_size(psram),
            psram_largest: heap_caps_get_largest_free_block(psram),
        }
    }
}
