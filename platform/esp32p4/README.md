# ESP32-P4 platform package

This Rust `std` package targets `riscv32imafc-esp-espidf`. Run Cargo from
`platform/esp32p4`. See [MPEG-2](../../docs/MPEG2.md) and
[companion](../../docs/COMPANION.md) for decode and wire rules.

## Build and board

`rust-toolchain.toml` pins nightly-2026-07-29 and `rust-src`.
`.cargo/config.toml` sets `build-std = ["std", "panic_abort"]`, ESP-IDF
v6.1, `ldproxy`, and the target. `sdkconfig.defaults` sets board options.
The rev-3.1 module has a 400 MHz CPU, 16 MiB flash, and 32 MiB x16
Hex-PSRAM at 250 MHz. Main and link stacks are 64 KiB; the factory partition is
2 MiB at `0x10000`. Decode runs on CPU0, USB on CPU1. Frame and stream
buffers request `MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT`. UART0 carries console
and logs. Its worker uses a 4 KiB PSRAM stack and four 512-byte records.
Progress appears every 300 pictures; `AV_COMPLETE` and memory totals appear
at title end.

```sh
cargo build --release --locked
ESPFLASH_PORT=/dev/serial/by-id/YOUR_UART_BRIDGE cargo run --release --locked
espflash monitor --port PORT \
  --elf target/riscv32imafc-esp-espidf/release/dvd-p4-esp32p4
```

The runner checks image size against the partition table and flashes 16 MiB
DIO at 80 MHz with pinned `esptool`. It stamps revisions 3.01–3.99;
`espflash` 4.5.0 stamps 0.00–1.99. `ESPFLASH_PORT` names the UART bridge.
Serial commands are `mem`, `decode INPUT.m2v [ITERATIONS]`, and `help`.
Paths use ESP-IDF VFS. A four-slot PSRAM frame pool needs a contiguous
frame; `mem` reports free and largest-block sizes.

## USB video tests

`usb-test` exposes a TinyUSB CDC request/status link. USB NAKs pace
MPEG-2 elementary-stream chunks. The firmware decodes on receipt.

```sh
cargo build --release --locked --features usb-test
ESPFLASH_PORT=/dev/serial/by-id/YOUR_UART_BRIDGE \
  cargo run --release --locked --features usb-test
python3 scripts/usb-stream.py /dev/cu.usbmodemXXXX INPUT.m2v --min-fps 24
python3 scripts/usb-stream.py /dev/cu.usbmodemXXXX --self-test
python3 scripts/usb-stream.py PORT /path/to/verified-sample.m2v \
  --benchmark-iterations 5
```

CDC VID/PID: `303a:4001`. `INPUT.m2v` is an elementary stream. FPS covers
USB receive/decode; optional guards check count/checksum. `STREAM/2` checks
USB CRC/bytes; SELFTEST compares scalar and PIE. BENCH holds at most 1 MiB
in PSRAM and times CPU0 with `rdcycle`. See
[diagnostic responses](../../docs/COMPANION.md).

## Remote drive and playback

`mmc-proxy` uses binary drive RPC. It reads LBAs 0 and 256 in 2,048-byte
blocks and reports capacity, prefixes, and FNV-1a-64 on UART0. Linux uses
CDC ACM and BSG paths:

```sh
cargo build --release --locked --features mmc-proxy
sudo /tmp/dvd-p4-host serve \
  /dev/serial/by-id/usb-Espressif_Systems_Espressif_Device_123456-if00 \
  /dev/bsg/1:0:0:0
```

`playback-proxy` resolves UDF/IFO/VOB routes and decodes LPCM, AC-3, MP2,
and DTS with pause, search, tracks, captions, and overlays. Limits: cell/VOB
bounds, 2 MiB per IFO, 1,024 chapters. Video uses credited visible YUV420.
Before PCM, after audio EOF, with empty audio queues, or on silent routes,
send all pictures. Otherwise, below 6,000/12,000/24,000 queued audio frames,
send one picture in four/three/two; above these levels send all. Reads and
PCM have priority; rendered audio times video.

```sh
cargo build --release --locked --features playback-proxy
XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-kiosk \
  /tmp/dvd-p4-host-av play /dev/bsg/1:0:0:0 \
  --p4 /dev/serial/by-id/usb-Espressif_Systems_Espressif_Device_123456-if00 \
  --title 1 --chapter 9
```

The host follows first-play. Controls and numeric/local button semantics
are in [navigation](../../docs/DVD_NAVIGATION.md). Rejected selections retain
the route. Direct-title mode rejects PGC commands (`NavigationCommands`);
use menus for them. Time seeks require linear routes. Live angle switching
is unsupported. `play iso:/path/to/test.iso --p4 usb` tests owned media.

Video/overlay scratch, CSS state, and AC-3 packet storage use PSRAM.
Default allocations below 16 KiB prefer internal RAM; PSRAM is the fallback.
A 32 KiB internal/DMA reserve supports system allocations.
The menu queue holds 64 NAV packets, including updates after a still picture.
Media failure retries after two seconds; stalled writes end after ten.
The firmware accepts another session after completion or link failure;
CDC session-end waits are bounded at three seconds. Update host and firmware
together. `play iso:/path/to/test.iso --p4 usb` tests owned fixtures.

`playback-timing` reports decode and overlay time per 30 pictures;
`playback-frame-budget` reports 300-picture coded-work windows. Release
builds report decoded/sent pictures, skips, credit wait, USB stalls, audio
underruns, and queue minimum. Run
`python3 tools/playback/p4_cadence.py UART_LOG` for 300-picture UART output
cadence, including waits and pacing.

## Verification and kernels

```sh
cargo clippy --release --locked -- -D warnings
cargo clippy --release --locked --features usb-test -- -D warnings
cargo clippy --release --locked --features mmc-proxy -- -D warnings
cargo clippy --release --locked --features playback-proxy -- -D warnings
```

Scalar MPEG-2 is the reference. P4 PIE runs Q15 IDCT, quantization, motion,
and fused coefficient decode. Portable Rust owns syntax/bounds/references;
this package owns PIE and unsafe FFI.
Instructions follow Espressif's
public [PIE guide](https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/SKILL.md)
and [instruction list](https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/references/instructions.md).
H.262 (02/2000) clauses 4.1, 6.1.3, 6.2.5–6.2.6, 6.3.10–6.3.11,
6.3.17–6.3.18, 7.2–7.6, Annex A, and Annex B Tables B.1,
B.3–B.4, B.9–B.10, B.12–B.16 govern those kernels.

Q15 IDCT and quantization follow the [decoder equations](../../docs/MPEG2.md).
128-bit loads require 16-byte alignment. Two-tap interpolation is
`ceil((a+b)/2) = (a|b)-((a^b)>>1)`; diagonal is `(a+b+c+d+2)>>2`.
Primary VLC uses eight DC/ten AC bits, then scalar reads for long codes.
USB reads 10,000-byte
chunks with assembly storage for crossing start codes. Hot PIE helpers use internal memory.

## CSS playback

[CSS.md](../../docs/CSS.md) defines key supply and supported acquisition.
Firmware accepts `DVD_P4_CSS_TITLE_KEYS`, `DVD_P4_CSS_DISC_KEY`, and
`DVD_P4_CSS_PLAYER_KEY` at build time. Host runtime variables do not set
firmware keys. Encrypted ISOs require supplied title-key sector intervals.
Use a private player-key file without key values in command arguments:

```sh
python3 scripts/build-css.py --player-key-file ~/Documents/css.txt -- \
  --release --locked --features playback-proxy,css-benchmark
```

The file has one key per nonempty line: ten hex digits or five hex bytes.
`--player-index N` selects a zero-based entry; the default is 0.
The image contains that credential. Keep the image outside Git.
[Testing](../../docs/TESTING.md) defines playback checks and limits.
