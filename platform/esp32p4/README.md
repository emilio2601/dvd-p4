# ESP32-P4 platform package

This Rust `std` package targets `riscv32imafc-esp-espidf`. Run Cargo from
`platform/esp32p4`. See [MPEG-2](../../docs/MPEG2.md) for the decoder and
[companion](../../docs/COMPANION.md) for the wire format.

## Build and board

`rust-toolchain.toml` pins nightly-2026-07-29 and `rust-src`.
`.cargo/config.toml` sets `build-std = ["std", "panic_abort"]`, ESP-IDF
v6.1, `ldproxy`, and the target. `sdkconfig.defaults` sets board options.
The rev-3.1 module has a 400 MHz CPU, 16 MiB flash, and 32 MiB x16
Hex-PSRAM at 250 MHz. The main stack is 64 KiB; the factory partition is
1,500 KiB at `0x10000`. Decode runs on CPU0, USB on CPU1. Frame and stream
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

CDC VID/PID is `303a:4001`. `INPUT.m2v` is an elementary stream. FPS
measures USB receive and decode. Optional guards check count and checksum.
`STREAM/2` checks USB CRC and bytes; SELFTEST compares scalar/PIE kernels.
BENCH holds at most 1 MiB in PSRAM and times CPU0 with `rdcycle`. The
[diagnostic protocol](../../docs/COMPANION.md) gives responses.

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

`playback-proxy` mounts UDF, validates IFO routes, and maps VOB addresses.
It plays LPCM, AC-3, MPEG-1 Layer II, or DTS Core with search, pause, track
selection, captions, and DVD overlays. Routes stop at cell and VOB bounds.
Limits are 2 MiB per IFO and 1,024 chapters. Video is visible YUV420 under credit.
The link sends one of every four, three, or two pictures below queued-audio
levels of 6,000, 12,000, or 24,000 frames; it sends all above that or on
silent routes. Disc reads and PCM have priority. Rendered audio times video.

```sh
cargo build --release --locked --features playback-proxy
XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-kiosk \
  /tmp/dvd-p4-host-av play /dev/bsg/1:0:0:0 \
  --p4 /dev/serial/by-id/usb-Espressif_Systems_Espressif_Device_123456-if00 \
  --title 1 --chapter 9
```

The host follows first-play by default. Host standard input accepts
`chapter N`, `audio N`, `subtitle N`, `seek SECONDS`, `pause`, `resume`,
`cc N`, `subtitles on/off`, `enter`, and `button N`. Video-window Enter
activates the default menu button. Rejected selections keep the route.
A link failure ends its DTR generation; a media failure retries after two
seconds. A stalled write ends after ten seconds. Host and firmware are
updated together. For owned fixtures, `play iso:/path/to/test.iso --p4 usb`
lets the host read sectors while P4 parses and decodes.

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

Scalar MPEG-2 kernels are the reference. P4 PIE runs Q15 IDCT,
quantization, motion, and fused coefficient decode. Portable Rust owns
syntax, bounds, and references; PIE and unsafe FFI stay in this package.
Instructions follow Espressif's
public [PIE guide](https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/SKILL.md)
and [instruction list](https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/references/instructions.md).
H.262 (02/2000) clauses 4.1, 6.1.3, 6.2.5–6.2.6, 6.3.10–6.3.11,
6.3.17–6.3.18, 7.2–7.6, Annex A, and Annex B Tables B.1,
B.3–B.4, B.9–B.10, B.12–B.16 govern those kernels.

Q15 IDCT shifts by 14 and 18, rounds halves away from zero, and clamps to
`[-256,255]`; 128-bit loads need 16-byte alignment. An oracle checks 8,707
blocks. Non-intra quantization uses `(2*q+sign(q))*weight*scale/32`,
truncates toward zero, clamps to `[-2048,2047]`, and adjusts coefficient 63;
3,968 cases are checked. Motion checks 123 cases. Two-tap interpolation is
`ceil((a+b)/2) = (a|b)-((a^b)>>1)` on tested silicon; diagonal is
`(a+b+c+d+2)>>2`. Primary VLC uses eight DC or ten AC bits; long codes use
the scalar reader. Tests cover every two-byte value at eight alignments.
USB reads 10,000-byte chunks; cross-chunk start codes use assembly storage.
Hot PIE helpers use internal memory. At 400 MHz CPU and 250 MHz PSRAM,
targets are about 35 buffered frames/s and 30 frames/s over USB.
