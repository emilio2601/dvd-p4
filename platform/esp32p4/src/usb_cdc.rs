//! Blocking byte-stream adapter for the USB-OTG TinyUSB CDC interface.

#![allow(unsafe_code)]

use std::{
    io::{self, Read, Write},
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

use esp_idf_svc::sys::ESP_OK;

/// Longest continuous period the host may leave the TX FIFO full before a
/// write is abandoned; matches the companion's own link write timeout.
const WRITE_STALL_LIMIT: Duration = Duration::from_secs(10);
/// Slice of a stalled write between DTR checks.
const WRITE_WAIT_SLICE_US: u32 = 100_000;
/// A single write that waits this long for FIFO space is reported.
const WRITE_STALL_REPORT: Duration = Duration::from_secs(1);
/// Milliseconds spent waiting for TX FIFO space over the process lifetime.
static STALL_MILLIS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static WRITE_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static WRITE_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static WRITE_CALLS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static SHORT_WRITES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static WRITE_BYTES: AtomicU32 = AtomicU32::new(0);
unsafe extern "C" {
    fn dvd_p4_tinyusb_install() -> i32;
    fn dvd_p4_tinyusb_read(buffer: *mut u8, capacity: usize, received: *mut usize) -> i32;
    fn dvd_p4_tinyusb_wait_readable(timeout_ticks: u32) -> i32;
    fn dvd_p4_tinyusb_write(buffer: *const u8, length: usize) -> usize;
    fn dvd_p4_tinyusb_kick();
    fn dvd_p4_tinyusb_wait_writable(timeout_us: u32) -> i32;
    #[cfg(feature = "playback-proxy")]
    fn dvd_p4_tinyusb_flush(timeout_ticks: u32) -> i32;
    fn dvd_p4_tinyusb_discard_output();
    fn dvd_p4_tinyusb_connected() -> bool;
    fn dvd_p4_tinyusb_connection_generation() -> u32;
}

/// Installed CDC interface exposed as a blocking ordered byte stream.
///
/// Zero-sized handle to the single installed CDC interface, so it is `Copy`:
/// the playback pipeline keeps one handle for receive work and gives one to
/// the writer task. The tasks can read and write at the same time. One task
/// owns all writes, so protocol frames do not overlap on the wire.
#[derive(Clone, Copy)]
pub(crate) struct UsbCdc;

impl UsbCdc {
    pub(crate) fn install() -> io::Result<Self> {
        // SAFETY: Called once by the main task. The shim installs TinyUSB and
        // its CDC interface using static/default descriptors.
        let result = unsafe { dvd_p4_tinyusb_install() };
        if result == ESP_OK {
            Ok(Self)
        } else {
            Err(io::Error::other(format!(
                "TinyUSB CDC install failed with ESP-IDF error {result}"
            )))
        }
    }

    /// Total milliseconds writes have spent waiting for TX FIFO space.
    #[cfg(feature = "playback-proxy")]
    pub(crate) fn stall_millis() -> u32 {
        STALL_MILLIS.load(Ordering::Relaxed)
    }

    #[cfg(feature = "playback-profile")]
    pub(crate) fn take_write_profile() -> (u32, u32, u32, u32, u32) {
        (
            WRITE_MICROS.swap(0, Ordering::Relaxed),
            WRITE_WAIT_MICROS.swap(0, Ordering::Relaxed),
            WRITE_CALLS.swap(0, Ordering::Relaxed),
            SHORT_WRITES.swap(0, Ordering::Relaxed),
            WRITE_BYTES.swap(0, Ordering::Relaxed),
        )
    }

    pub(crate) fn wait_connected(&self) {
        while !Self::connected() {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits until the current DTR generation ends. The counter observes a
    /// quick close/reopen that occurs while recovery is waiting.
    pub(crate) fn wait_session_end(&self) {
        let failed_generation = Self::connection_generation();
        while Self::connected() && Self::connection_generation() == failed_generation {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Wait for a CDC generation to close, with a bound for hosts that leave
    /// DTR asserted after their process exits.
    #[cfg(feature = "playback-proxy")]
    pub(crate) fn wait_session_end_for(&self, limit: Duration) {
        let generation = Self::connection_generation();
        let started = Instant::now();
        while Self::connected()
            && Self::connection_generation() == generation
            && started.elapsed() < limit
        {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Discards bytes already received, such as the tail of a previous host
    /// session, so a new session starts on a frame boundary.
    pub(crate) fn discard_input(&self) -> io::Result<usize> {
        let mut discard = [0_u8; 512];
        let mut total = 0;
        loop {
            let count = Self::read_once(&mut discard)?;
            if count == 0 {
                return Ok(total);
            }
            total += count;
        }
    }

    /// Waits up to `timeout_ticks` for queued output to reach the host.
    #[cfg(feature = "playback-proxy")]
    pub(crate) fn drain_output(&self, timeout_ticks: u32) -> bool {
        // SAFETY: The installed interface owns the TX FIFO; this only starts
        // pending transfers and waits, bounded by the tick budget.
        unsafe { dvd_p4_tinyusb_flush(timeout_ticks) == ESP_OK }
    }

    /// Drops bytes still queued for a host that stopped reading, so the next
    /// session does not begin with the tail of an abandoned frame.
    pub(crate) fn discard_output(&self) {
        // SAFETY: The installed interface owns the TX FIFO; clearing it only
        // discards queued bytes.
        unsafe { dvd_p4_tinyusb_discard_output() }
    }

    fn connected() -> bool {
        // SAFETY: The installed TinyUSB interface remains alive for the
        // process lifetime; this reads only the CDC DTR connection state.
        unsafe { dvd_p4_tinyusb_connected() }
    }

    fn connection_generation() -> u32 {
        // SAFETY: The shim updates this atomic counter from the TinyUSB line
        // state callback and exposes a lock-free snapshot.
        unsafe { dvd_p4_tinyusb_connection_generation() }
    }

    /// Reads only bytes already in the existing CDC FIFO.
    #[cfg(feature = "playback-proxy")]
    pub(crate) fn try_read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        if destination.is_empty() {
            return Ok(0);
        }
        let count = Self::read_once(destination)?;
        if count != 0 {
            return Ok(count);
        }
        if !Self::connected() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "USB host disconnected",
            ));
        }
        Err(io::ErrorKind::WouldBlock.into())
    }

    /// Bounds an idle receive wait so the playback task can service audio.
    #[cfg(feature = "playback-proxy")]
    pub(crate) fn wait_readable_tick(&self) {
        // SAFETY: The shim owns the receive semaphore. No buffer is borrowed.
        let _ = unsafe { dvd_p4_tinyusb_wait_readable(1) };
    }

    fn read_once(destination: &mut [u8]) -> io::Result<usize> {
        let mut count = 0_usize;
        // SAFETY: `destination` covers its reported writable length and
        // both pointers remain valid for this synchronous shim call.
        let result =
            unsafe { dvd_p4_tinyusb_read(destination.as_mut_ptr(), destination.len(), &mut count) };
        if result != ESP_OK {
            return Err(io::Error::other(format!(
                "USB read failed with ESP-IDF error {result}"
            )));
        }
        if count > destination.len() {
            return Err(io::Error::other("invalid USB read count"));
        }
        Ok(count)
    }

    /// Waits for free TX FIFO space, checking DTR between bounded slices,
    /// until space appears, the host disconnects, or `deadline` passes.
    fn wait_writable_within(deadline: Instant) -> io::Result<()> {
        loop {
            // SAFETY: The installed interface owns the TX FIFO; this only
            // starts pending transfers and waits for TX completion, bounded
            // by the supplied microsecond budget.
            let result = unsafe { dvd_p4_tinyusb_wait_writable(WRITE_WAIT_SLICE_US) };
            if result == ESP_OK {
                return Ok(());
            }
            if !Self::connected() {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "USB host disconnected",
                ));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("USB write stalled with ESP-IDF error {result}"),
                ));
            }
        }
    }

    fn write_once(source: &[u8]) -> io::Result<usize> {
        let started = Instant::now();
        let deadline = started + WRITE_STALL_LIMIT;
        let mut waited = false;
        loop {
            // SAFETY: `source` is readable for its reported length and TinyUSB
            // copies accepted bytes into its owned TX FIFO.
            let count = unsafe { dvd_p4_tinyusb_write(source.as_ptr(), source.len()) };
            if count > source.len() {
                return Err(io::Error::other("invalid USB write count"));
            }
            if count != 0 {
                #[cfg(feature = "playback-profile")]
                {
                    let micros = u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX);
                    WRITE_MICROS.fetch_add(micros, Ordering::Relaxed);
                    WRITE_CALLS.fetch_add(1, Ordering::Relaxed);
                    WRITE_BYTES
                        .fetch_add(u32::try_from(count).unwrap_or(u32::MAX), Ordering::Relaxed);
                    if count < source.len() {
                        SHORT_WRITES.fetch_add(1, Ordering::Relaxed);
                    }
                    if waited {
                        WRITE_WAIT_MICROS.fetch_add(micros, Ordering::Relaxed);
                    }
                }
                if waited {
                    let stalled = started.elapsed();
                    STALL_MILLIS.fetch_add(
                        u32::try_from(stalled.as_millis()).unwrap_or(u32::MAX),
                        Ordering::Relaxed,
                    );
                    if stalled >= WRITE_STALL_REPORT {
                        log::warn!("usb_cdc write_stalled_ms={}", stalled.as_millis());
                    }
                }
                return Ok(count);
            }
            waited = true;
            if !Self::connected() {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "USB host disconnected",
                ));
            }
            Self::wait_writable_within(deadline)?;
        }
    }
}

impl Read for UsbCdc {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        if destination.is_empty() {
            return Ok(0);
        }
        loop {
            let count = Self::read_once(destination)?;
            if count != 0 {
                return Ok(count);
            }
            if !Self::connected() {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "USB host disconnected",
                ));
            }
            // The receive callback wakes this task as soon as TinyUSB has
            // copied a USB OUT packet into its existing FIFO. One tick is a
            // bounded fallback for a missed wake-up or DTR change.
            // SAFETY: The shim owns a binary semaphore for the installed
            // CDC interface. This call does not access destination storage.
            let _ = unsafe { dvd_p4_tinyusb_wait_readable(1) };
        }
    }
}

impl Write for UsbCdc {
    fn write(&mut self, source: &[u8]) -> io::Result<usize> {
        if source.is_empty() {
            return Ok(0);
        }
        Self::write_once(source)
    }

    /// Starts transfer of queued bytes without waiting for completion; short
    /// control frames would otherwise sit below the bulk packet size.
    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: The installed interface owns the TX FIFO; this only starts
        // a transfer of whatever is queued.
        unsafe { dvd_p4_tinyusb_kick() };
        Ok(())
    }
}
