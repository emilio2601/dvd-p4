//! USB-OTG TinyUSB CDC transport for live elementary-stream decoding.
//!
//! Espressif's `esp_tinyusb` component supplies a CDC-ACM interface backed by
//! bulk endpoints. The bounded TinyUSB RX FIFO applies USB backpressure while
//! the decoder consumes arbitrary input chunks. UART0 remains the log console.

#![allow(unsafe_code)]

use std::{
    io::{self, Read},
    thread,
    time::{Duration, Instant},
};

use esp_idf_svc::sys::ESP_OK;

use crate::{psram::PsramBuffer, runner};

const PROTOCOL_VERSION: u8 = 2;
const MAX_COMMAND_BYTES: usize = 128;
const RX_BUFFER_BYTES: u32 = 10_000;
const IO_TIMEOUT_TICKS: u32 = 100;
const PAYLOAD_IDLE_POLLS: u8 = 10;
const MAX_BENCHMARK_BYTES: usize = 1024 * 1024;
const TX_BENCHMARK_BYTES: usize = 64 * 1024 * 1024;
const TX_PATTERN: u8 = 0xa5;
const FNV1A64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

pub fn run_server() -> ! {
    let mut usb = UsbTransport::install().expect("install USB-OTG TinyUSB stream driver");
    log::info!(
        "usb_stream_server protocol={} rx_buffer={} interface=usb-otg-tinyusb-cdc",
        PROTOCOL_VERSION,
        RX_BUFFER_BYTES
    );

    loop {
        let line = match usb.read_command_line() {
            Ok(line) => line,
            Err(error) => {
                log::warn!("usb stream command read failed: {error}");
                continue;
            }
        };
        match parse_command(&line) {
            Ok(Command::Ping(version)) => {
                let response = format!("DVDP4-PONG/{version}\n");
                if let Err(error) = usb.write_all(response.as_bytes()) {
                    log::warn!("usb stream ping response failed: {error}");
                }
            }
            Ok(Command::Stream(request)) => handle_stream(&mut usb, request),
            Ok(Command::Benchmark(request)) => handle_benchmark(&mut usb, request),
            Ok(Command::TransmitBenchmark) => handle_transmit_benchmark(&mut usb),
            Ok(Command::SelfTest(version)) => handle_self_test(&mut usb, version),
            Err(error) => {
                log::warn!("usb stream protocol error: {error}");
                let response = format!("DVDP4-ERR/1 header={}\n", protocol_text(&error));
                if let Err(write_error) = usb.write_all(response.as_bytes()) {
                    log::warn!("usb stream error response failed: {write_error}");
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StreamRequest {
    version: u8,
    bytes: u64,
    expected_fnv1a64: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BenchmarkRequest {
    bytes: usize,
    iterations: u32,
    expected_fnv1a64: u64,
}

enum Command {
    Ping(u8),
    Stream(StreamRequest),
    Benchmark(BenchmarkRequest),
    TransmitBenchmark,
    SelfTest(u8),
}

fn parse_command(line: &str) -> Result<Command, String> {
    let mut words = line.split_ascii_whitespace();
    match words.next() {
        Some(command @ ("DVDP4-PING/1" | "DVDP4-PING/2")) => {
            if words.next().is_some() {
                Err("ping_has_extra_fields".into())
            } else {
                Ok(Command::Ping(if command.ends_with('2') { 2 } else { 1 }))
            }
        }
        Some(command @ ("DVDP4-STREAM/1" | "DVDP4-STREAM/2")) => {
            let version = if command.ends_with('2') { 2 } else { 1 };
            let bytes = words
                .next()
                .ok_or("stream_requires_byte_count")?
                .parse::<u64>()
                .map_err(|_| "invalid_stream_byte_count")?;
            if bytes == 0 {
                return Err("stream_byte_count_must_be_nonzero".into());
            }
            let expected_fnv1a64 = if version == 1 {
                let digest = words.next().ok_or("stream_requires_fnv1a64")?;
                let digest = digest.strip_prefix("0x").unwrap_or(digest);
                Some(u64::from_str_radix(digest, 16).map_err(|_| "invalid_stream_fnv1a64")?)
            } else {
                None
            };
            if words.next().is_some() {
                return Err("stream_has_extra_fields".into());
            }
            Ok(Command::Stream(StreamRequest {
                version,
                bytes,
                expected_fnv1a64,
            }))
        }
        Some("DVDP4-BENCH/1") => {
            let bytes = words
                .next()
                .ok_or("benchmark_requires_byte_count")?
                .parse::<usize>()
                .map_err(|_| "invalid_benchmark_byte_count")?;
            if !(1..=MAX_BENCHMARK_BYTES).contains(&bytes) {
                return Err("benchmark_byte_count_out_of_range".into());
            }
            let iterations = words
                .next()
                .ok_or("benchmark_requires_iterations")?
                .parse::<u32>()
                .map_err(|_| "invalid_benchmark_iterations")?;
            if !(1..=20).contains(&iterations) {
                return Err("benchmark_iterations_out_of_range".into());
            }
            let digest = words.next().ok_or("benchmark_requires_fnv1a64")?;
            let digest = digest.strip_prefix("0x").unwrap_or(digest);
            let expected_fnv1a64 =
                u64::from_str_radix(digest, 16).map_err(|_| "invalid_benchmark_fnv1a64")?;
            if words.next().is_some() {
                return Err("benchmark_has_extra_fields".into());
            }
            Ok(Command::Benchmark(BenchmarkRequest {
                bytes,
                iterations,
                expected_fnv1a64,
            }))
        }
        Some("DVDP4-TX/1") => {
            if words.next().is_some() {
                Err("transmit_benchmark_has_extra_fields".into())
            } else {
                Ok(Command::TransmitBenchmark)
            }
        }
        Some("DVDP4-SELFTEST/1") => {
            if words.next().is_some() {
                Err("selftest_has_extra_fields".into())
            } else {
                Ok(Command::SelfTest(1))
            }
        }
        _ => Err("unknown_command_or_protocol_version".into()),
    }
}

#[allow(clippy::cast_precision_loss)]
fn handle_transmit_benchmark(usb: &mut UsbTransport) {
    let ready = format!("DVDP4-TX-READY/1 bytes={TX_BENCHMARK_BYTES}\n");
    if let Err(error) = usb.write_all(ready.as_bytes()) {
        log::warn!("USB transmit benchmark ready response failed: {error}");
        return;
    }
    let payload = [TX_PATTERN; dvd_p4_companion_protocol::MAX_FRAME_PAYLOAD as usize];
    let started = Instant::now();
    let result = usb.write_repeated(&payload, TX_BENCHMARK_BYTES);
    let elapsed = started.elapsed();
    let response = match result {
        Ok(()) => {
            let mib_per_second =
                TX_BENCHMARK_BYTES as f64 / elapsed.as_secs_f64() / (1024.0 * 1024.0);
            format!(
                "DVDP4-TX-OK/1 bytes={TX_BENCHMARK_BYTES} elapsed_us={} mib_s={mib_per_second:.3}\n",
                elapsed.as_micros()
            )
        }
        Err(error) => format!(
            "DVDP4-ERR/1 transmit_benchmark={}\n",
            protocol_text(&error.to_string())
        ),
    };
    if let Err(error) = usb.write_all(response.as_bytes()) {
        log::warn!("USB transmit benchmark final response failed: {error}");
    }
}

#[allow(clippy::cast_precision_loss)]
fn handle_stream(usb: &mut UsbTransport, request: StreamRequest) {
    let ready = format!("DVDP4-READY/{} bytes={}\n", request.version, request.bytes);
    if let Err(error) = usb.write_all(ready.as_bytes()) {
        log::warn!("usb stream ready response failed: {error}");
        return;
    }

    let started = Instant::now();
    let (decode_result, drain_result, received, actual_fnv1a64) = {
        let mut payload =
            PayloadReader::new(usb, request.bytes, request.expected_fnv1a64.is_some());
        let decode_result = runner::decode_realtime_reader(&mut payload);
        let drain_result = payload.drain_remaining();
        (
            decode_result,
            drain_result,
            payload.received,
            payload.fnv1a64,
        )
    };
    let elapsed = started.elapsed();

    let result = match (decode_result, drain_result) {
        (_, Err(error)) => Err(format!("transport={}", protocol_text(&error.to_string()))),
        (Err(error), Ok(())) => Err(format!("decode={}", protocol_text(&error))),
        (Ok(_), Ok(()))
            if request
                .expected_fnv1a64
                .is_some_and(|expected| actual_fnv1a64 != Some(expected)) =>
        {
            Err(format!(
                "fnv1a64_mismatch expected={:#018x} actual={:#018x}",
                request.expected_fnv1a64.expect("guard checked as present"),
                actual_fnv1a64.expect("version 1 enables FNV")
            ))
        }
        (Ok(report), Ok(())) => Ok(report),
    };

    let response = match result {
        Ok(report) => {
            let seconds = elapsed.as_secs_f64().max(f64::EPSILON);
            let input_mib_per_second = received as f64 / seconds / (1024.0 * 1024.0);
            let frames_per_second = report.frames as f64 / seconds;
            if let Some(actual_fnv1a64) = actual_fnv1a64 {
                log::info!(
                    "usb_stream_summary input_bytes={received} frames={} elapsed_us={} input_mib_per_second={input_mib_per_second:.3} frames_per_second={frames_per_second:.3} checksum={:#018x} fnv1a64={actual_fnv1a64:#018x}",
                    report.frames,
                    elapsed.as_micros(),
                    report.checksum
                );
                format!(
                    "DVDP4-OK/1 bytes={received} frames={} elapsed_us={} input_mib_s={input_mib_per_second:.3} fps={frames_per_second:.3} checksum={:#018x} fnv1a64={actual_fnv1a64:#018x}\n",
                    report.frames,
                    elapsed.as_micros(),
                    report.checksum
                )
            } else {
                log::info!(
                    "usb_stream_summary input_bytes={received} frames={} elapsed_us={} input_mib_per_second={input_mib_per_second:.3} frames_per_second={frames_per_second:.3} checksum={:#018x} transport=usb_crc+byte_count",
                    report.frames,
                    elapsed.as_micros(),
                    report.checksum
                );
                format!(
                    "DVDP4-OK/2 bytes={received} frames={} elapsed_us={} input_mib_s={input_mib_per_second:.3} fps={frames_per_second:.3} checksum={:#018x} transport=usb_crc+byte_count\n",
                    report.frames,
                    elapsed.as_micros(),
                    report.checksum
                )
            }
        }
        Err(error) => {
            log::error!(
                "usb_stream_failed input_bytes={received} elapsed_us={} error={error}",
                elapsed.as_micros()
            );
            format!(
                "DVDP4-ERR/{} bytes={received} elapsed_us={} {error}\n",
                request.version,
                elapsed.as_micros()
            )
        }
    };
    if let Err(error) = usb.write_all(response.as_bytes()) {
        log::warn!("usb stream final response failed: {error}");
    }
}

#[allow(clippy::cast_precision_loss)]
fn handle_benchmark(usb: &mut UsbTransport, request: BenchmarkRequest) {
    let mut stream = match PsramBuffer::try_allocate(request.bytes) {
        Ok(stream) => stream,
        Err(error) => {
            let response = format!(
                "DVDP4-ERR/1 benchmark_allocation={}\n",
                protocol_text(&error.to_string())
            );
            let _ = usb.write_all(response.as_bytes());
            return;
        }
    };
    let ready = format!(
        "DVDP4-BENCH-READY/1 bytes={} iterations={}\n",
        request.bytes, request.iterations
    );
    if let Err(error) = usb.write_all(ready.as_bytes()) {
        log::warn!("USB benchmark ready response failed: {error}");
        return;
    }

    let receive_started = Instant::now();
    let (read_result, drain_result, received, actual_fnv1a64) = {
        let mut payload = PayloadReader::new(usb, request.bytes as u64, true);
        let read_result = read_payload_exact(&mut payload, stream.as_mut());
        let drain_result = if read_result.is_err() {
            payload.drain_remaining()
        } else {
            Ok(())
        };
        (
            read_result,
            drain_result,
            payload.received,
            payload.fnv1a64.expect("benchmark enables FNV-1a"),
        )
    };
    let receive_elapsed = receive_started.elapsed();
    let receive_result = read_result
        .and(drain_result)
        .map_err(|error| format!("transport={}", protocol_text(&error.to_string())))
        .and_then(|()| {
            if actual_fnv1a64 == request.expected_fnv1a64 {
                Ok(())
            } else {
                Err(format!(
                    "fnv1a64_mismatch expected={:#018x} actual={actual_fnv1a64:#018x}",
                    request.expected_fnv1a64
                ))
            }
        });
    if let Err(error) = receive_result {
        let response = format!(
            "DVDP4-ERR/1 bytes={received} elapsed_us={} {error}\n",
            receive_elapsed.as_micros()
        );
        let _ = usb.write_all(response.as_bytes());
        return;
    }

    let response = match runner::benchmark_buffered_decode_bytes(
        stream.as_ref(),
        request.iterations,
    ) {
        Ok(report) => format!(
            "DVDP4-BENCH-OK/1 bytes={received} iterations={} frames_per_iteration={} decoded_frames={} cycles_per_frame={:.3} fps={:.3} checksum={:#018x} fnv1a64={actual_fnv1a64:#018x}\n",
            request.iterations,
            report.frames_per_iteration,
            report.decoded_frames,
            report.cycles_per_frame,
            report.frames_per_second,
            report.checksum
        ),
        Err(error) => format!(
            "DVDP4-ERR/1 bytes={received} benchmark={}\n",
            protocol_text(&error)
        ),
    };
    if let Err(error) = usb.write_all(response.as_bytes()) {
        log::warn!("USB benchmark final response failed: {error}");
    }
}

fn handle_self_test(usb: &mut UsbTransport, version: u8) {
    unsafe extern "C" {
        fn dvd_p4_tinyusb_copy_self_test() -> i32;
    }
    // SAFETY: the self-test owns its separate RAM buffers and frees them
    // before returning. It does not use the live USB FIFOs.
    let copy_result = unsafe { dvd_p4_tinyusb_copy_self_test() };
    let checked = if copy_result == 0 {
        runner::validate_target_kernels()
    } else {
        Err(format!("FIFO copy self-test: {copy_result}"))
    };
    let response = match checked {
        Ok(report) => format!(
            "DVDP4-SELFTEST-OK/{version} motion_cases={} idct_cases={} quantization_cases={} fifo_copy=exact result=exact\n",
            report.motion_cases, report.idct_cases, report.quantization_cases
        ),
        Err(error) => format!("DVDP4-ERR/{version} selftest={}\n", protocol_text(&error)),
    };
    if let Err(error) = usb.write_all(response.as_bytes()) {
        log::warn!("USB self-test response failed: {error}");
    }
}

fn read_payload_exact(payload: &mut PayloadReader<'_>, destination: &mut [u8]) -> io::Result<()> {
    let mut offset = 0;
    let mut staging = [0_u8; RX_BUFFER_BYTES as usize];
    while offset < destination.len() {
        let request = (destination.len() - offset).min(staging.len());
        let count = payload.read(&mut staging[..request])?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "USB payload ended before its declared byte count",
            ));
        }
        destination[offset..offset + count].copy_from_slice(&staging[..count]);
        offset += count;
    }
    debug_assert_eq!(payload.remaining, 0);
    Ok(())
}

fn protocol_text(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_ascii_graphic() {
                character
            } else {
                '_'
            }
        })
        .collect()
}

struct PayloadReader<'a> {
    usb: &'a mut UsbTransport,
    remaining: u64,
    received: u64,
    fnv1a64: Option<u64>,
}

impl<'a> PayloadReader<'a> {
    const fn new(usb: &'a mut UsbTransport, bytes: u64, fnv1a64: bool) -> Self {
        Self {
            usb,
            remaining: bytes,
            received: 0,
            fnv1a64: if fnv1a64 { Some(FNV1A64_OFFSET) } else { None },
        }
    }

    fn drain_remaining(&mut self) -> io::Result<()> {
        let mut discard = [0_u8; 4 * 1_024];
        while self.read(&mut discard)? != 0 {}
        Ok(())
    }
}

impl Read for PayloadReader<'_> {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || destination.is_empty() {
            return Ok(0);
        }
        let request = usize::try_from(self.remaining)
            .unwrap_or(usize::MAX)
            .min(destination.len());
        let count = self.usb.read_connected(&mut destination[..request])?;
        let count_u64 = u64::try_from(count).expect("USB read count fits in u64");
        self.remaining -= count_u64;
        self.received += count_u64;
        if let Some(digest) = &mut self.fnv1a64 {
            for &byte in &destination[..count] {
                *digest = (*digest ^ u64::from(byte)).wrapping_mul(FNV1A64_PRIME);
            }
        }
        Ok(count)
    }
}

struct UsbTransport;

unsafe extern "C" {
    fn dvd_p4_tinyusb_install() -> i32;
    fn dvd_p4_tinyusb_read(buffer: *mut u8, capacity: usize, received: *mut usize) -> i32;
    fn dvd_p4_tinyusb_write(buffer: *const u8, length: usize) -> usize;
    fn dvd_p4_tinyusb_flush(timeout_ticks: u32) -> i32;
    fn dvd_p4_tinyusb_kick();
    fn dvd_p4_tinyusb_wait_writable(timeout_us: u32) -> i32;
    fn dvd_p4_tinyusb_connected() -> bool;
}

impl UsbTransport {
    fn install() -> Result<Self, String> {
        // SAFETY: This runs once on the main task. The shim installs the
        // TinyUSB task and CDC interface using static/default descriptors.
        let result = unsafe { dvd_p4_tinyusb_install() };
        if result == ESP_OK {
            Ok(Self)
        } else {
            Err(format!(
                "TinyUSB CDC driver install failed with ESP-IDF error {result}"
            ))
        }
    }

    fn read_command_line(&mut self) -> io::Result<String> {
        let mut line = Vec::with_capacity(MAX_COMMAND_BYTES);
        let mut byte = [0_u8; 1];
        loop {
            self.read_waiting(&mut byte)?;
            match byte[0] {
                b'\n' => {
                    if !line.is_empty() {
                        return String::from_utf8(line).map_err(|_| {
                            io::Error::new(io::ErrorKind::InvalidData, "command is not UTF-8")
                        });
                    }
                }
                b'\r' => {}
                0x20..=0x7e if line.len() < MAX_COMMAND_BYTES => line.push(byte[0]),
                0x20..=0x7e => {
                    line.clear();
                    self.discard_through_newline()?;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "command exceeds 128 bytes",
                    ));
                }
                _ => {
                    line.clear();
                    self.discard_through_newline()?;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "command contains a non-ASCII byte",
                    ));
                }
            }
        }
    }

    fn discard_through_newline(&mut self) -> io::Result<()> {
        let mut byte = [0_u8; 1];
        while self.read_waiting(&mut byte)? != 0 && byte[0] != b'\n' {}
        Ok(())
    }

    fn read_waiting(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(count) = Self::read_once(destination)? {
                return Ok(count);
            }
        }
    }

    fn read_connected(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        for _ in 0..PAYLOAD_IDLE_POLLS {
            if let Some(count) = Self::read_once(destination)? {
                return Ok(count);
            }
            // SAFETY: The TinyUSB CDC interface remains installed for the
            // server lifetime; this only reads its DTR connection state.
            if !unsafe { dvd_p4_tinyusb_connected() } {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "USB host disconnected",
                ));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "USB payload was idle for too long",
        ))
    }

    fn read_once(destination: &mut [u8]) -> io::Result<Option<usize>> {
        debug_assert!(!destination.is_empty());
        for _ in 0..IO_TIMEOUT_TICKS {
            let mut count = 0_usize;
            // SAFETY: `destination` covers `destination.len()` writable bytes;
            // both pointers remain valid for the synchronous read call.
            let result = unsafe {
                dvd_p4_tinyusb_read(destination.as_mut_ptr(), destination.len(), &mut count)
            };
            if result != ESP_OK {
                return Err(io::Error::other(format!(
                    "USB read failed with ESP-IDF error {result}"
                )));
            }
            if count > destination.len() {
                return Err(io::Error::other("invalid USB read count"));
            }
            if count != 0 {
                return Ok(Some(count));
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(None)
    }

    fn write_all(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            // SAFETY: `bytes` is readable for its reported length; TinyUSB
            // copies accepted bytes into its owned TX FIFO.
            let count = unsafe { dvd_p4_tinyusb_write(bytes.as_ptr(), bytes.len()) };
            if count > bytes.len() {
                return Err(io::Error::other("invalid USB write count"));
            }
            if count == 0 {
                // SAFETY: The interface remains installed; this only reads its
                // DTR state before a bounded attempt to drain the TX FIFO.
                if !unsafe { dvd_p4_tinyusb_connected() } {
                    return Err(io::Error::new(
                        io::ErrorKind::NotConnected,
                        "USB host disconnected",
                    ));
                }
                Self::flush()?;
                continue;
            }
            bytes = &bytes[count..];
        }
        Self::flush()
    }

    fn write_repeated(&mut self, pattern: &[u8], mut remaining: usize) -> io::Result<()> {
        while remaining != 0 {
            let mut bytes = &pattern[..remaining.min(pattern.len())];
            while !bytes.is_empty() {
                // SAFETY: `bytes` is readable for its reported length. TinyUSB
                // copies accepted bytes into its owned TX FIFO.
                let count = unsafe { dvd_p4_tinyusb_write(bytes.as_ptr(), bytes.len()) };
                if count > bytes.len() {
                    return Err(io::Error::other("invalid USB write count"));
                }
                if count == 0 {
                    if !unsafe { dvd_p4_tinyusb_connected() } {
                        return Err(io::Error::new(
                            io::ErrorKind::NotConnected,
                            "USB host disconnected",
                        ));
                    }
                    // SAFETY: The interface remains installed. This waits for
                    // space in its TX FIFO for a bounded interval.
                    let result = unsafe { dvd_p4_tinyusb_wait_writable(100_000) };
                    if result != ESP_OK {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("USB write stalled with ESP-IDF error {result}"),
                        ));
                    }
                    continue;
                }
                bytes = &bytes[count..];
                remaining -= count;
            }
            // SAFETY: The installed interface owns the TX FIFO. This starts
            // transfer of queued bytes without waiting for the FIFO to drain.
            unsafe { dvd_p4_tinyusb_kick() };
        }
        Self::flush()
    }

    fn flush() -> io::Result<()> {
        // SAFETY: TinyUSB owns all pending TX storage. This waits for the
        // configured CDC FIFO to reach the host or the timeout to expire.
        let result = unsafe { dvd_p4_tinyusb_flush(IO_TIMEOUT_TICKS) };
        if result == ESP_OK {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("USB flush failed with ESP-IDF error {result}"),
            ))
        }
    }
}
