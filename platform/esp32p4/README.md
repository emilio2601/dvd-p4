# ESP32-P4 platform package

This isolated Rust `std` application targets `riscv32imafc-esp-espidf` through
ESP-IDF. It is excluded from the root workspace so host checks do not require
Espressif's SDK or toolchain. Run every embedded Cargo command from this
directory so Cargo discovers the local target, nightly, linker, and runner.

The portable codec retains scalar correctness references. This package owns
PSRAM allocation, the recycling frame pool, PIE kernels, cycle measurement,
native-USB testing, logging, and target-specific code placement. The
retained kernel contracts are documented in
`../../docs/ESP32P4_OPTIMIZATIONS.md`; the current one-core result is in
`../../docs/ESP32P4_PERFORMANCE.md`.

## Pinned target

- Rust `nightly-2026-07-29` with `rust-src`
- target `riscv32imafc-esp-espidf`
- ESP-IDF `v5.5.3`
- `esp-idf-svc` `0.52.1`
- `embuild` `0.33`
- `ldproxy` `0.3.5`
- `espflash` `4.5.0`

The measured rev-3.1 module has a 400 MHz CPU, 16 MiB flash, and 32 MiB x16
Hex-PSRAM. `sdkconfig.defaults` selects 250 MHz PSRAM, PSRAM execute-in-place,
a 256 KiB L2 cache with 128-byte lines, and a protected 32 KiB main-task stack.
General allocation stays in internal RAM; frame and stream buffers opt into
`MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT` explicitly and do not fall back to
internal RAM.

## Build and run

The default build is the retained one-core PIE, fused-coefficient, packed-table,
and hot-code configuration. These optimizations are the ESP32-P4 baseline, not
Cargo features:

```sh
cargo build --release --locked
cargo run --release --locked
```

The configured runner flashes 16 MiB DIO at 80 MHz and starts the monitor. Use
`espflash` directly with `--port PORT` if automatic serial-port discovery is
ambiguous.

At the serial prompt:

```text
mem
decode INPUT.m2v [ITERATIONS]
help
```

`decode` uses the production real-time kernel configuration. File-based
commands require the path to be available through the ESP-IDF VFS; this package
does not yet define board-specific SDMMC wiring or mount policy.

The four-slot recycling frame pool allocates frames in PSRAM, freezes without
copying, and recycles storage only after the decoder and all output handles
release it. `mem` reports free and largest-block sizes for internal RAM and
PSRAM; verify that one contiguous frame allocation fits before long runs.

## Live USB decode

`usb-test` turns the ESP32-P4's high-speed USB-OTG interface into a data-only
TinyUSB CDC streaming port. Its USB OUT/IN endpoints carry a small
request/status protocol and MPEG-2 bytes; UART0 remains the console and log
transport. The firmware decodes each chunk as it arrives, immediately drops
published frame handles, and relies on the TinyUSB RX FIFO and USB NAKs for
backpressure. It never retains the complete compressed stream or returns pixel
data to the host. ESP-IDF pins the main decode task to CPU0; the default
multicore `esp_tinyusb` task runs on CPU1 and performs transport work only.

Build and flash the server from this directory:

```sh
cargo build --release --locked --features usb-test
cargo run --release --locked --features usb-test
```

The configured `cargo run` runner opens a monitor after flashing. Close that
monitor before starting the host sender if it selected the same USB-OTG CDC
device; only one process should own the data port. Application logs are on
UART0 in this mode.

Then use the USB-OTG CDC device (default Espressif VID/PID `303a:4001`) from the
host. On macOS, use the `/dev/cu.*` path rather than `/dev/tty.*`:

```sh
python3 scripts/usb-stream.py /dev/cu.usbmodemXXXX INPUT.m2v \
  --expected-frames 5395 \
  --expected-checksum 0xa1045667a253cbd7 \
  --min-fps 24
```

The input must currently be an MPEG-2 **video elementary stream**, normally
named `.m2v`. Program streams (`.mpg`), transport streams, PES packets, and VOB
files still require a demuxer that this repository does not yet implement.
The reported FPS is end-to-end wall-clock receive/decode throughput, including
USB stalls; this mode intentionally runs as fast as host/device backpressure
allows instead of pacing from MPEG timestamps. The expected frame/checksum
arguments are optional reproducibility guards for known inputs. See
[`../../docs/USB_STREAMING.md`](../../docs/USB_STREAMING.md) for the protocol,
failure behavior, and transport rationale.

## Unified USB tests

The same `usb-test` image can run the target kernel oracles without input:

```sh
python3 scripts/usb-stream.py /dev/cu.usbmodemXXXX --self-test
```

For a buffered decode-only benchmark, it accepts up to 1 MiB into PSRAM, runs
the kernel and complete scalar-versus-PIE oracles, warms the production path,
and measures repeated CPU0 decodes with `rdcycle`. USB transfer is excluded:

```sh
python3 scripts/usb-stream.py PORT /path/to/verified-sample.m2v \
  --benchmark-iterations 5 \
  --expected-frames 13 \
  --expected-checksum 0x0a1e33358bfa7208
```

The sender verifies the FNV-1a-64 transport guard. The result reports
`cycles_per_frame` and `fps`; USB transfer and the untimed oracle/warm-up
decodes are excluded.

## Verification

The platform-specific static check is:

```sh
cargo clippy --release --locked -- -D warnings
cargo clippy --release --locked --features usb-test -- -D warnings
```

Run the root workspace checks and the separate fuzz-workspace compile described
in `../../AGENTS.md` as well. A performance record should include the input
digest, ELF digest, feature set, CPU/PSRAM/flash configuration, run count,
cycles/frame, checksum, and stack/memory observations.
