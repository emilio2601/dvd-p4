#[cfg(all(
    not(feature = "usb-test"),
    not(feature = "mmc-proxy"),
    not(feature = "playback-proxy")
))]
use std::io::{self, Read};

#[cfg(not(any(feature = "mmc-proxy", feature = "playback-proxy")))]
use dvd_p4_mpeg2::DecodeLimits;

#[cfg(feature = "playback-proxy")]
mod async_log;
#[cfg(feature = "css-benchmark")]
mod css_benchmark;
#[cfg(any(
    feature = "usb-test",
    feature = "css-benchmark",
    feature = "playback-profile",
    feature = "playback-proxy"
))]
mod cycles;
#[cfg(feature = "playback-frame-budget")]
mod frame_budget;
#[cfg(all(
    feature = "playback-proxy",
    not(feature = "playback-profile"),
    not(feature = "playback-frame-budget")
))]
mod frame_headroom;
#[cfg(not(feature = "mmc-proxy"))]
mod idct_pie;
#[cfg(not(feature = "mmc-proxy"))]
mod memory;
#[cfg(any(feature = "mmc-proxy", feature = "playback-proxy"))]
mod mmc_proxy;
#[cfg(not(feature = "mmc-proxy"))]
mod motion_pie;
#[cfg(feature = "playback-proxy")]
mod parallel_slices;
#[cfg(feature = "playback-proxy")]
mod playback_engine;
#[cfg(feature = "playback-proxy")]
mod playback_proxy;
#[cfg(not(feature = "mmc-proxy"))]
mod psram;
#[cfg(not(feature = "mmc-proxy"))]
mod quant_pie;
#[cfg(not(any(feature = "mmc-proxy", feature = "playback-proxy")))]
mod runner;
#[cfg(any(feature = "mmc-proxy", feature = "playback-proxy"))]
mod usb_cdc;
#[cfg(feature = "usb-test")]
mod usb_stream;

#[cfg(all(feature = "usb-test", feature = "mmc-proxy"))]
compile_error!("usb-test and mmc-proxy select incompatible USB protocols");
#[cfg(all(feature = "usb-test", feature = "playback-proxy"))]
compile_error!("usb-test and playback-proxy select incompatible USB protocols");
#[cfg(all(feature = "mmc-proxy", feature = "playback-proxy"))]
compile_error!("mmc-proxy and playback-proxy select incompatible USB protocols");
#[cfg(all(feature = "playback-profile", feature = "playback-frame-budget"))]
compile_error!("playback-profile and playback-frame-budget are separate timing modes");

fn main() {
    esp_idf_svc::sys::link_patches();
    #[cfg(feature = "playback-proxy")]
    {
        #[cfg(target_os = "espidf")]
        memory::install_failure_probe();
        let before = memory::snapshot();
        async_log::initialize();
        memory::record("before_uart_logger", before);
        memory::sample("after_uart_logger");
    }
    #[cfg(not(feature = "playback-proxy"))]
    esp_idf_svc::log::EspLogger::initialize_default();

    #[cfg(not(any(feature = "mmc-proxy", feature = "playback-proxy")))]
    {
        let limits = DecodeLimits::default();
        log::info!("DVD-P4 REALTIME READY");
        log::info!(
            "decoder_limits width={} height={} unit_bytes={}",
            limits.max_width,
            limits.max_height,
            limits.max_unit_bytes
        );
        print_memory();
    }
    #[cfg(feature = "css-benchmark")]
    css_benchmark::run();
    #[cfg(feature = "usb-test")]
    usb_stream::run_server();
    #[cfg(feature = "mmc-proxy")]
    mmc_proxy::run();
    #[cfg(feature = "playback-proxy")]
    playback_proxy::run();
    #[cfg(all(
        not(feature = "usb-test"),
        not(feature = "mmc-proxy"),
        not(feature = "playback-proxy")
    ))]
    {
        print_help();
        command_loop();
    }
}

#[cfg(all(
    not(feature = "usb-test"),
    not(feature = "mmc-proxy"),
    not(feature = "playback-proxy")
))]
fn command_loop() {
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
                                run_command(trimmed);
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

#[cfg(all(
    not(feature = "usb-test"),
    not(feature = "mmc-proxy"),
    not(feature = "playback-proxy")
))]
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
        "decode" => runner::parse_realtime_decode_command(&mut words),
        _ => Err(format!("unknown command: {command}")),
    };
    if let Err(error) = result {
        log::error!("command error={error}");
    }
}

#[cfg(all(
    not(feature = "usb-test"),
    not(feature = "mmc-proxy"),
    not(feature = "playback-proxy")
))]
fn print_help() {
    log::info!("commands: mem | decode INPUT.m2v [ITERATIONS] | help");
}

#[cfg(not(any(feature = "mmc-proxy", feature = "playback-proxy")))]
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
