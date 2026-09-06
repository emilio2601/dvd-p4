#[cfg(not(feature = "usb-test"))]
use std::io::{self, Read};

use dvd_p4_mpeg2::DecodeLimits;

#[cfg(feature = "usb-test")]
mod cycles;
mod idct_pie;
mod memory;
mod motion_pie;
mod psram;
mod quant_pie;
mod runner;
#[cfg(feature = "usb-test")]
mod usb_stream;

fn main() {
    esp_idf_svc::sys::link_patches();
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
    #[cfg(feature = "usb-test")]
    usb_stream::run_server();
    #[cfg(not(feature = "usb-test"))]
    {
        print_help();
        command_loop();
    }
}

#[cfg(not(feature = "usb-test"))]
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

#[cfg(not(feature = "usb-test"))]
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

#[cfg(not(feature = "usb-test"))]
fn print_help() {
    log::info!("commands: mem | decode INPUT.m2v [ITERATIONS] | help");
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
