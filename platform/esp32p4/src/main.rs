use std::io::{self, Read};

use dvd_p4_mpeg2::DecodeLimits;

#[cfg(feature = "serial-stream")]
mod cycles;
#[cfg(feature = "realtime")]
mod idct_pie;
mod memory;
#[cfg(feature = "realtime")]
mod motion_pie;
#[cfg(feature = "realtime")]
mod psram;
#[cfg(feature = "realtime")]
mod quant_pie;
#[cfg(feature = "realtime")]
mod runner;
#[cfg(feature = "serial-stream")]
mod serial;

fn main() {
    esp_idf_svc::sys::link_patches();
    #[cfg(feature = "serial-stream")]
    {
        serial::install_buffered_console().expect("install buffered UART0 console");
        serial::extend_benchmark_watchdog().expect("extend serial benchmark watchdog");
    }
    esp_idf_svc::log::EspLogger::initialize_default();

    let limits = DecodeLimits::default();
    log::info!("DVD-P4 REALTIME READY");
    log::info!(
        "decoder_limits width={} height={} unit_bytes={}",
        limits.max_width,
        limits.max_height,
        limits.max_unit_bytes
    );
    print_memory();
    print_help();
    command_loop();
}

fn command_loop() {
    const MAX_SERIAL_STREAM_BYTES: usize = 1024 * 1024;

    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = String::with_capacity(128);
    let mut bytes = [0u8; 64];
    log::info!("serial command reader ready");
    loop {
        match input.read(&mut bytes) {
            Ok(0) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Ok(count) => {
                for &byte in &bytes[..count] {
                    match byte {
                        b'\r' | b'\n' => {
                            if !line.is_empty() {
                                let trimmed = line.trim();
                                match parse_stream_request(trimmed, MAX_SERIAL_STREAM_BYTES) {
                                    Ok(Some((expected_bytes, iterations, expected_fnv1a64))) => {
                                        receive_and_benchmark_stream(
                                            expected_bytes,
                                            iterations,
                                            expected_fnv1a64,
                                        );
                                    }
                                    Ok(None) => run_command(trimmed),
                                    Err(error) => log::error!("command error={error}"),
                                }
                                line.clear();
                            }
                        }
                        8 | 127 => {
                            line.pop();
                        }
                        b'\t' | 0x20..=0x7e if line.len() < 512 => line.push(char::from(byte)),
                        _ => {
                            line.clear();
                        }
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => {
                log::error!("serial read failed: {error}");
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

#[cfg(feature = "serial-stream")]
fn receive_and_benchmark_stream(expected_bytes: usize, iterations: u32, expected_fnv1a64: u64) {
    let mut stream = match psram::PsramBuffer::try_allocate(expected_bytes) {
        Ok(stream) => stream,
        Err(error) => {
            log::error!("stream allocation error={error}");
            log::info!("serial command reader ready");
            return;
        }
    };
    log::info!(
        "stream ready bytes={expected_bytes} iterations={iterations} expected_fnv1a64={expected_fnv1a64:#018x}"
    );
    if let Err(error) = serial::flush_output() {
        log::error!("stream handshake error={error}");
        log::info!("serial command reader ready");
        return;
    }
    let started = std::time::Instant::now();
    if let Err(error) = serial::read_exact_raw(stream.as_mut()) {
        log::error!("stream receive error={error}");
        log::info!("serial command reader ready");
        return;
    }
    let elapsed = started.elapsed();
    let actual_fnv1a64 = fnv1a64(stream.as_ref());
    let mib_per_second = stream.as_ref().len() as f64 / elapsed.as_secs_f64() / (1024.0 * 1024.0);
    log::info!(
        "stream received bytes={} elapsed_us={} mib_per_second={mib_per_second:.3} fnv1a64={actual_fnv1a64:#018x}",
        stream.as_ref().len(),
        elapsed.as_micros()
    );
    if actual_fnv1a64 != expected_fnv1a64 {
        log::error!(
            "stream checksum mismatch expected={expected_fnv1a64:#018x} actual={actual_fnv1a64:#018x}"
        );
    } else if let Err(error) = runner::benchmark_streamed_decode_bytes(stream.as_ref(), iterations)
    {
        log::error!("stream benchmark error={error}");
    }
    log::info!("serial command reader ready");
}

#[cfg(not(feature = "serial-stream"))]
fn receive_and_benchmark_stream(_expected_bytes: usize, _iterations: u32, _expected_fnv1a64: u64) {
    log::error!("stream-benchmark requires the serial-stream firmware feature");
}

fn parse_stream_request(
    line: &str,
    maximum_bytes: usize,
) -> Result<Option<(usize, u32, u64)>, String> {
    let mut words = line.split_ascii_whitespace();
    if words.next() != Some("stream-benchmark") {
        return Ok(None);
    }
    let expected_bytes = words
        .next()
        .ok_or("stream-benchmark requires BYTES ITERATIONS FNV1A64")?
        .parse::<usize>()
        .map_err(|_| "stream byte count must be an integer")?;
    if !(1..=maximum_bytes).contains(&expected_bytes) {
        return Err(format!(
            "stream byte count must be between 1 and {maximum_bytes}"
        ));
    }
    let iterations = words
        .next()
        .ok_or("stream-benchmark requires ITERATIONS")?
        .parse::<u32>()
        .map_err(|_| "stream iterations must be an integer")?;
    if !(1..=20).contains(&iterations) {
        return Err("stream iterations must be between 1 and 20".into());
    }
    let digest = words.next().ok_or("stream-benchmark requires FNV1A64")?;
    let digest = digest.strip_prefix("0x").unwrap_or(digest);
    let expected_fnv1a64 =
        u64::from_str_radix(digest, 16).map_err(|_| "stream FNV1A64 must be hexadecimal")?;
    if words.next().is_some() {
        return Err("stream-benchmark received extra arguments".into());
    }
    Ok(Some((expected_bytes, iterations, expected_fnv1a64)))
}

#[cfg(feature = "serial-stream")]
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn run_command(line: &str) {
    let mut words = line.split_ascii_whitespace();
    let Some(command) = words.next() else {
        return;
    };
    let result = match command {
        "help" => {
            print_help();
            Ok(())
        }
        "mem" => {
            print_memory();
            Ok(())
        }
        #[cfg(feature = "realtime")]
        "decode" => runner::parse_realtime_decode_command(&mut words),
        _ => Err(format!("unknown command: {command}")),
    };
    if let Err(error) = result {
        log::error!("command error={error}");
    }
}

fn print_help() {
    #[cfg(feature = "realtime")]
    log::info!("commands: mem | decode INPUT.m2v [ITERATIONS] | help");
    #[cfg(not(feature = "realtime"))]
    log::info!("commands: mem | help");
    #[cfg(feature = "serial-stream")]
    log::info!("serial benchmark: stream-benchmark BYTES ITERATIONS FNV1A64");
}

fn print_memory() {
    let snapshot = memory::snapshot();
    log::info!(
        "mem internal_free={} internal_largest={} psram_free={} psram_largest={}",
        snapshot.internal_free,
        snapshot.internal_largest,
        snapshot.psram_free,
        snapshot.psram_largest
    );
}
