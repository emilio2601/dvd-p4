#![allow(unsafe_code)]

use esp_idf_svc::sys::{
    MALLOC_CAP_8BIT, MALLOC_CAP_INTERNAL, MALLOC_CAP_SPIRAM, heap_caps_get_free_size,
    heap_caps_get_largest_free_block, heap_caps_get_minimum_free_size,
};
#[cfg(feature = "playback-proxy")]
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[cfg(feature = "playback-proxy")]
static PENDING: Mutex<Option<(&'static str, MemorySnapshot)>> = Mutex::new(None);
#[cfg(feature = "playback-proxy")]
static INTERNAL_FREE_MIN: AtomicUsize = AtomicUsize::new(usize::MAX);
#[cfg(feature = "playback-proxy")]
static INTERNAL_LARGEST_MIN: AtomicUsize = AtomicUsize::new(usize::MAX);

#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(feature = "playback-proxy"), allow(dead_code))]
pub struct MemorySnapshot {
    pub internal_free: usize,
    pub internal_largest: usize,
    pub internal_low_water: usize,
    pub default_internal_free: usize,
    pub default_internal_largest: usize,
    pub psram_free: usize,
    pub psram_largest: usize,
    pub psram_low_water: usize,
}

pub fn snapshot() -> MemorySnapshot {
    let internal = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    let default_internal = MALLOC_CAP_INTERNAL | esp_idf_svc::sys::MALLOC_CAP_DEFAULT;
    let psram = MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT;
    // SAFETY: These ESP-IDF queries have no pointer arguments and only inspect
    // the initialized heap-capability registry after `link_patches()`.
    unsafe {
        MemorySnapshot {
            internal_free: heap_caps_get_free_size(internal),
            internal_largest: heap_caps_get_largest_free_block(internal),
            internal_low_water: heap_caps_get_minimum_free_size(internal),
            default_internal_free: heap_caps_get_free_size(default_internal),
            default_internal_largest: heap_caps_get_largest_free_block(default_internal),
            psram_free: heap_caps_get_free_size(psram),
            psram_largest: heap_caps_get_largest_free_block(psram),
            psram_low_water: heap_caps_get_minimum_free_size(psram),
        }
    }
}

#[cfg(feature = "playback-proxy")]
pub fn sample(stage: &'static str) -> MemorySnapshot {
    let current = snapshot();
    record(stage, current);
    current
}

#[cfg(feature = "playback-proxy")]
pub fn record(stage: &'static str, current: MemorySnapshot) {
    INTERNAL_FREE_MIN.fetch_min(current.internal_free, Ordering::Relaxed);
    INTERNAL_LARGEST_MIN.fetch_min(current.internal_largest, Ordering::Relaxed);
    let mut pending = PENDING.lock().unwrap();
    if let Some((pending_stage, pending_sample)) = pending.take()
        && !emit(pending_stage, pending_sample)
    {
        *pending = Some((pending_stage, pending_sample));
    }
    if pending.is_none() && !emit(stage, current) {
        *pending = Some((stage, current));
    }
}

#[cfg(feature = "playback-proxy")]
fn emit(stage: &'static str, current: MemorySnapshot) -> bool {
    let line = crate::async_log::LogLine::new(
        log::Level::Info,
        "memory",
        format_args!(
            "mem stage={stage} internal_free={} internal_largest={} internal_low_water={} default_internal_free={} default_internal_largest={} psram_free={} psram_largest={} psram_low_water={}",
            current.internal_free,
            current.internal_largest,
            current.internal_low_water,
            current.default_internal_free,
            current.default_internal_largest,
            current.psram_free,
            current.psram_largest,
            current.psram_low_water
        ),
    );
    crate::async_log::try_enqueue(line).is_ok()
}

#[cfg(feature = "playback-proxy")]
pub fn minimums() -> (usize, usize) {
    (
        INTERNAL_FREE_MIN.load(Ordering::Relaxed),
        INTERNAL_LARGEST_MIN.load(Ordering::Relaxed),
    )
}

#[cfg(all(feature = "playback-proxy", target_os = "espidf"))]
pub fn task_stack_free_min_bytes() -> u32 {
    // SAFETY: A null task handle selects the calling FreeRTOS task.
    unsafe { esp_idf_svc::sys::uxTaskGetStackHighWaterMark2(std::ptr::null_mut()) }
}

#[cfg(all(feature = "playback-proxy", target_os = "espidf"))]
pub fn install_failure_probe() {
    // SAFETY: The callback is static and uses only ESP-IDF heap queries and
    // ROM UART output. It does not allocate or acquire a Rust logger lock.
    let result =
        unsafe { esp_idf_svc::sys::heap_caps_register_failed_alloc_callback(Some(failed_alloc)) };
    assert_eq!(result, 0, "register heap failure probe");
}

#[cfg(all(feature = "playback-proxy", target_os = "espidf"))]
unsafe extern "C" fn failed_alloc(size: usize, caps: u32, function_name: *const std::ffi::c_char) {
    let internal = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    // SAFETY: The allocator calls this after a failed request. These queries
    // do not allocate, and ROM output avoids the Rust logger and stdout lock.
    unsafe {
        let free = heap_caps_get_free_size(internal);
        let largest = heap_caps_get_largest_free_block(internal);
        let matching_free = heap_caps_get_free_size(caps);
        let matching_largest = heap_caps_get_largest_free_block(caps);
        esp_idf_svc::sys::esp_rom_printf(
            c"heap_alloc_failed size=%u caps=0x%x caller=%s task=%s matching_free=%u matching_largest=%u internal_free=%u internal_largest=%u\n"
                .as_ptr(),
            size as u32,
            caps,
            function_name,
            esp_idf_svc::sys::pcTaskGetName(std::ptr::null_mut()),
            matching_free as u32,
            matching_largest as u32,
            free as u32,
            largest as u32,
        );
    }
}
