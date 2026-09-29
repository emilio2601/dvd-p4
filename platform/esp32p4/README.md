# ESP32-P4 platform package

This Rust `std` application targets `riscv32imafc-esp-espidf` through ESP-IDF.
The root workspace excludes this package, so host checks do not need the
Espressif SDK. Run every Cargo command below from this directory. Decoder derivations are in
`docs/MPEG2.md`; proxy framing is in `docs/COMPANION.md`.

## Target configuration

The local configuration pins Rust `nightly-2026-07-29`, `rust-src`,
`build-std = ["std", "panic_abort"]`, ESP-IDF v6.1, `ldproxy`, and target
`riscv32imafc-esp-espidf`. `sdkconfig.defaults` is the source of truth for
board settings. The rev-3.1 module has a 400 MHz CPU, 16 MiB flash, and
32 MiB x16 Hex-PSRAM at 250 MHz. The main task stack is 64 KiB; the factory
app partition is 1500 KiB at `0x10000`. Decode runs on CPU0 and USB on CPU1.
Frame and stream buffers request `MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT` without
an internal-RAM fallback. Console and logs use UART0.

## Build and run

```sh
cargo build --release --locked
ESPFLASH_PORT=/dev/serial/by-id/YOUR_UART_BRIDGE cargo run --release --locked
```

The factory app partition is 1500 KiB at offset `0x10000`. The runner checks
the image size against the generated partition table before it writes flash.
The runner flashes 16 MiB DIO at 80 MHz with the pinned `esptool` and stamps
revisions 3.01 through 3.99 (`espflash 4.5.0` stamps 0.00 through 1.99). Set
`ESPFLASH_PORT` to the UART bridge, not the USB-OTG CDC endpoint. Monitor:

```sh
espflash monitor --port PORT \
  --elf target/riscv32imafc-esp-espidf/release/dvd-p4-esp32p4
```

Serial commands: `mem`, `decode INPUT.m2v [ITERATIONS]`, `help`. Paths must
exist in the ESP-IDF VFS. The four-slot frame pool
lives in PSRAM. `mem` reports free and largest-block sizes. Verify one
contiguous frame fits before long runs.

## Live USB decode

`usb-test` makes the USB-OTG interface a TinyUSB CDC port for a request/status
protocol and MPEG-2 bytes. The firmware decodes each chunk on arrival and uses
USB NAKs for backpressure. It does not store the stream or return pixels.

```sh
cargo build --release --locked --features usb-test
ESPFLASH_PORT=/dev/serial/by-id/YOUR_UART_BRIDGE \
  cargo run --release --locked --features usb-test
```

Then use the CDC device (VID/PID `303a:4001`, `/dev/cu.*` on macOS):

```sh
python3 scripts/usb-stream.py /dev/cu.usbmodemXXXX INPUT.m2v --min-fps 24
```

The input must be an MPEG-2 video elementary stream (`.m2v`). Program streams,
transport streams, PES, and VOB are rejected. FPS is wall-clock
receive-plus-decode throughput with no timestamp pacing. Frame count and checksum arguments are optional guards. `STREAM/2` uses
USB CRC and the declared byte count; the buffered benchmark uses FNV-1a-64.

## Unified USB tests

The same image runs the kernel oracles without input:

```sh
python3 scripts/usb-stream.py /dev/cu.usbmodemXXXX --self-test
```

The buffered benchmark accepts up to 1 MiB into PSRAM, runs the
scalar-versus-PIE oracles, and times CPU0 decodes with `rdcycle`. It reports
`cycles_per_frame` and `fps` without USB transfer or oracle time:

```sh
python3 scripts/usb-stream.py PORT /path/to/verified-sample.m2v \
  --benchmark-iterations 5
```

## M0 remote drive

`mmc-proxy` speaks the frozen binary drive-RPC profile. It reads LBAs 0 and
256 through the 2048-byte block device and logs capacity, sector prefixes, and
FNV-1a-64 digests on UART0. It cannot be combined with `usb-test`.

```sh
cargo build --release --locked --features mmc-proxy
```

After flashing, run the companion on the Linux host with the CDC ACM and BSG
paths:

```sh
sudo /tmp/dvd-p4-host serve \
  /dev/serial/by-id/usb-Espressif_Systems_Espressif_Device_123456-if00 \
  /dev/bsg/1:0:0:0
```

## Playback proxy

`playback-proxy` mounts UDF and uses the shared `LinearTitle` IFO validator
and VOB address mapping. It supports LPCM, AC-3, or DTS Core, chapter and time search,
pause, audio and subtitle selection, captions, and frame-associated overlays.
The selected route stops at cell and VOB file boundaries. IFO files are
limited to 2 MiB and titles to 1,024 chapters. Video uses packed visible
YUV420 under receiver credit. The host's audio clock is the master. Menus
are not connected to normal P4 input. See `docs/COMPANION.md` for the
remaining playback blockers.

```sh
cargo build --release --locked --features playback-proxy
XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-kiosk \
  /tmp/dvd-p4-host-av play /dev/bsg/1:0:0:0 \
  --p4 /dev/serial/by-id/usb-Espressif_Systems_Espressif_Device_123456-if00 \
  --title 1 --chapter 9
```

After flashing, use `chapter N`, `audio N`, `subtitle N`, `seek SECONDS`,
`pause`, `resume`, `cc N`, or `subtitles on/off` on host standard input.
Rejected selections retain the active route. Link failure ends the DTR
session generation; media failure retries after two seconds. A stalled write
ends the link after ten seconds. Update host and firmware together because
playback frames have no version field. For owned fixtures, `play iso:/path/to/test.iso --p4 usb` reads sectors
on the host. The P4 does DVD parsing and decoding.

## Verification

```sh
cargo clippy --release --locked -- -D warnings
cargo clippy --release --locked --features usb-test -- -D warnings
cargo clippy --release --locked --features mmc-proxy -- -D warnings
cargo clippy --release --locked --features playback-proxy -- -D warnings
```

Then run the checks in `AGENTS.md` and `docs/TESTING.md`.

## Decoder optimizations

Scalar kernels in `mpeg2` are the reference. The P4 selects Q15 PIE IDCT,
PIE quantization and motion, and fused coefficient decoding. Geometry,
syntax, bounds, reference, and transaction decisions stay in portable Rust.
PIE and unsafe FFI stay in `platform/esp32p4`; the codec denies unsafe code.
PIE instructions follow Espressif's public
[PIE guide](https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/SKILL.md)
and [instruction list](https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/references/instructions.md).
H.262 (02/2000), second edition, governs coefficient syntax (6.2.5–6.2.6,
6.3.10–6.3.11, 6.3.17–6.3.18, 7.2–7.3, Annex B Tables B.1, B.3–B.4,
B.9–B.10, B.12–B.16), quantization (4.1, 7.4.1–7.4.5, Tables 7-4, 7-6),
IDCT (7.5, Annex A), and motion (6.1.3, 7.6.3–7.6.4, 7.6.6–7.6.8).
No DVD, player, or codec implementation source was inspected.

The Q15 IDCT shifts horizontally by 14 to a signed Q1 `i16`, then vertically
by 18; each rounds halves away from zero and saturates to [-256,255]. It can
differ from Q22 by one unit. A 128-bit load needs 16-byte alignment. The
oracle checks 8,707 Q15 blocks. Non-intra quantization forms
`2*q + sign(q)`, multiplies by `weight*scale`, divides by 32 toward zero,
clamps to [-2048,2047], and applies coefficient-63 mismatch control. The
benchmark checks 3,968 non-intra cases. Motion tests cover 123 cases;
scalar comparison checks each optimized kernel. The checked
`PredictionBlock` has 8 or 16 samples. Two-tap prediction is
`ceil((a+b)/2) = (a|b) - ((a^b)>>1)`; the byte shift is unsigned on the
tested silicon. Diagonal prediction is `(a+b+c+d+2)>>2`.

Primary VLC tables use eight DC bits or ten AC bits; long codes use the
checked scalar reader. Tests cover all 65,536 two-byte values at eight
alignments. The USB reader uses 10,000-byte chunks, matching the CDC RX
FIFO; cross-chunk start-code units alone use assembly storage. PIE and hot
helpers live in internal memory. At 400 MHz with 250 MHz PSRAM, 720x480
MP@ML decode targets about 35 frames/s buffered on CPU0 and 30 over USB.
These are elementary-stream regression targets, not full A/V throughput.
