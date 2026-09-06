# ESP32-P4 platform package

This isolated Rust `std` application targets `riscv32imafc-esp-espidf` through
ESP-IDF. It is excluded from the root workspace so host checks do not require
Espressif's SDK or toolchain. Run every embedded Cargo command from this
directory so Cargo discovers the local target, nightly, linker, and runner.

The portable codec retains scalar correctness references. This package owns
PSRAM allocation, the recycling frame pool, PIE kernels, cycle measurement,
UART transport, logging, and target-specific code placement. The retained
kernel contracts are documented in `../../docs/ESP32P4_OPTIMIZATIONS.md`; the
current one-core result is in `../../docs/ESP32P4_PERFORMANCE.md`.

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

The default feature is `realtime`, which selects the retained one-core PIE,
packed-table, and hot-code configuration without the benchmark-only comparison
paths:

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

## Host-fed benchmark

`serial-stream` adds the raw 2,000,000-baud receiver and cycle counter around
the same `realtime` configuration. Before timing, it runs the target kernel
oracles and compares one complete scalar-Q15 decode with one complete real-time
decode. It then warms the real-time path and measures only repeated real-time
decodes. It is a measurement harness, not the production feature selection.

Build and flash it with:

```sh
cargo build --release --locked --features serial-stream
cargo run --release --locked --features serial-stream
```

Send a verified stream from a second terminal. For the 13-picture bounded
sample documented in `../../docs/ESP32P4_PERFORMANCE.md`:

```sh
python3 scripts/stream-benchmark.py PORT /path/to/verified-sample.m2v 5 \
  --expected-frames-per-iteration 13 \
  --expected-checksum 0x0a1e33358bfa7208
```

The sender validates the input byte count, frame count, output checksum, and a
minimum 24.0 fps by default. It computes the FNV-1a-64 transport guard before
sending and waits for the firmware's `serial_stream_summary`, whose current
performance fields are `realtime_cycles_per_frame` and `realtime_fps`. Serial
transfer time and the untimed oracle/warm-up decodes are excluded.

## Verification

The platform-specific static check is:

```sh
cargo clippy --release --locked -- -D warnings
```

Run the root workspace checks and the separate fuzz-workspace compile described
in `../../AGENTS.md` as well. A performance record should include the input
digest, ELF digest, feature set, CPU/PSRAM/flash configuration, run count,
cycles/frame, checksum, and stack/memory observations.
