# ESP32-P4 platform package

This Rust `std` application targets `riscv32imafc-esp-espidf` through ESP-IDF.
The root workspace excludes this package, so host checks do not need the
Espressif SDK. Run every Cargo command below from this directory. Scalar reference derivations: `docs/MPEG2.md`. Companion protocol:
`docs/COMPANION.md`.

## Target configuration

Pins: Rust `nightly-2026-07-29` with `rust-src` and
`build-std = ["std", "panic_abort"]`, `ESP_IDF_VERSION=v5.5.3`, `MCU=esp32p4`,
linker `ldproxy`, runner `scripts/flash.sh`, rustflags `--cfg espidf_time64`,
`-C target-cpu=sifive-e76`, `-C target-feature=+unaligned-scalar-mem`.

The rev-3.1 module has a 400 MHz CPU, 16 MiB flash, and 32 MiB x16 Hex-PSRAM.
`sdkconfig.defaults`:

```text
CONFIG_ESP_MAIN_TASK_STACK_SIZE=32768
CONFIG_ESP_SYSTEM_EVENT_TASK_STACK_SIZE=4096
CONFIG_FREERTOS_IDLE_TASK_STACKSIZE=4096
CONFIG_PTHREAD_TASK_STACK_SIZE_DEFAULT=4096
CONFIG_ESP_MAIN_TASK_AFFINITY_CPU0=y
CONFIG_ESPTOOLPY_FLASHSIZE_16MB=y
CONFIG_ESPTOOLPY_FLASHSIZE="16MB"
CONFIG_SPIRAM=y
CONFIG_SPIRAM_MODE_HEX=y
CONFIG_SPIRAM_SPEED_250M=y
CONFIG_SPIRAM_USE_CAPS_ALLOC=y
CONFIG_SPIRAM_MEMTEST=y
CONFIG_SPIRAM_XIP_FROM_PSRAM=y
CONFIG_CACHE_L2_CACHE_256KB=y
CONFIG_CACHE_L2_CACHE_LINE_128B=y
# CONFIG_ESP_TASK_WDT_CHECK_IDLE_TASK_CPU0 is not set
CONFIG_ESP_CONSOLE_SECONDARY_NONE=y
CONFIG_TINYUSB_CDC_ENABLED=y
CONFIG_TINYUSB_CDC_RX_BUFSIZE=10000
CONFIG_TINYUSB_CDC_TX_BUFSIZE=32768
CONFIG_TINYUSB_CDC_EP_BUFSIZE=16384
```

The decode task stays on CPU0, the USB task on CPU1. Frame and stream buffers
request `MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT` and do not fall back to internal
RAM. Console and logs stay on UART0.

## Build and run

```sh
cargo build --release --locked
ESPFLASH_PORT=/dev/serial/by-id/YOUR_UART_BRIDGE cargo run --release --locked
```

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
receive-plus-decode throughput with no timestamp pacing. Frame count and
checksum arguments are optional guards. The sender verifies the FNV-1a-64
transport guard.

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

## Version-2 playback proxy

`playback-proxy` uses the unified companion protocol through
`RemoteMmcTransportV2`, which holds one synchronous drive request while it
accepts credit and audio-clock messages. The firmware negotiates v2, mounts UDF, requires
`VIDEO_TS.IFO` and `VTS_01_0.IFO`, and reads `VTS_01_1.VOB` through
`VTS_01_9.VOB` in order. It sends packed visible YUV420 in presentation order
under receiver credit. IFO cells and IFO audio selection are not used. A PTS
regression, such as a cell boundary, opens a new A/V epoch.

Audio uses the first DVD LPCM substream. Only 48 kHz, 16-bit, stereo is
accepted. Big-endian samples become S16LE. Samples before the first PTS anchor
are discarded. Five PSRAM packet buffers and audio credits bound the path.
Packets split below the 16 KiB limit. The host audio clock is the master.

A link or protocol failure ends the session. The firmware waits for the CDC
DTR generation to end and renegotiates on the next connection. Media failures
retry every two seconds. A write stalls up to ten seconds before the link is
dead, matching the companion timeout.

```sh
cargo build --release --locked --features playback-proxy
```

After flashing, run the companion on the Linux host. Video needs a Weston or
other Wayland/EGL session:

```sh
XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-kiosk \
  /tmp/dvd-p4-host-av play \
  /dev/serial/by-id/usb-Espressif_Systems_Espressif_Device_123456-if00 \
  /dev/bsg/1:0:0:0
```

## Verification

```sh
cargo clippy --release --locked -- -D warnings
cargo clippy --release --locked --features usb-test -- -D warnings
cargo clippy --release --locked --features mmc-proxy -- -D warnings
cargo clippy --release --locked --features playback-proxy -- -D warnings
```

Then run the checks in `AGENTS.md` and `docs/TESTING.md`.

## Decoder optimizations

The codec is derived from ITU-T Recommendation H.262 (02/2000), second
edition. No existing DVD, player, or codec source was inspected.

| Topic | Clauses |
| --- | --- |
| Coefficient syntax, VLCs | 6.2.5-6.2.6, 6.3.10-6.3.11, 6.3.17-6.3.18, 7.2-7.3, Annex B Tables B.1, B.3-B.4, B.9-B.10, B.12-B.16 |
| Inverse quantization | 4.1, 7.4.1-7.4.5, Tables 7-4, 7-6 |
| Inverse DCT | 7.5, Annex A |
| Motion reconstruction, prediction | 6.1.3, 7.6.3-7.6.4, 7.6.6, 7.6.6.4, 7.6.7.1, 7.6.8 |

PIE code follows Espressif's public instruction documentation:

- <https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/SKILL.md>
- <https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/references/instructions.md>

### Policy and safety boundary

`mpeg2` exposes `InverseDctKernel`, `InverseQuantizationKernel`, and
`MotionCompensationKernel`. Portable constructors select Q22 IDCT and scalar
kernels. Every ESP32-P4 build selects Q15 PIE IDCT, PIE quantization, PIE
motion, and fused coefficient paths. Geometry, bounds, syntax, reference, and
transaction decisions stay in portable Rust. Assembly receives validated
fixed-size blocks or prediction plans and restores caller-visible PIE state.
PIE and unsafe FFI live only in `platform/esp32p4`. The codec build denies
unsafe code.

### IDCT and intra placement

The transform is the two-round Q15 IDCT in `docs/MPEG2.md`: horizontal
shift 14 to a Q1 signed 16-bit intermediate, vertical shift 18, halves rounded
away from zero, then `[-256,255]` saturation. It may differ by one unit from
the Q22 oracle. 128-bit load inputs need 16-byte alignment. The oracle checks
8,707 Q15 cases.
DC-only entries handle a pure DC fill and the DC-plus-coefficient-63 mismatch
case. Intra VLC decode inverse-quantizes each AC coefficient at its
inverse-scan destination with mismatch control at end-of-block, keeping reader
positions and DC-predictor rollback.

### Inverse quantization

For non-intra `q` the PIE quantizer forms `2*q + sign(q)`, multiplies by
`weight*scale`, divides by 32 toward zero, and clamps to `[-2048,2047]`. An
XACC sum applies coefficient-63 mismatch control. The benchmark runs 3,968
non-intra cases. The full stream must match the portable Q15/quantization
oracle.

### Coefficient decoding

Eight-bit primary DC tables and a ten-bit primary AC table with secondary
pages serve common codes. Long codes and short tails use the checked scalar
reader. Tests
compare all 65,536 two-byte values at all eight alignments. Linear scale with
the default matrix reduces to `(2*q + sign(q)) * quantiser_scale_code`. A
slice with the maximum 1,536 bits of a legal escape-coded block omits per-VLC
tail checks until coefficient 63. The start-code assembler scans nonzero
payload in 16-byte groups.

### Motion compensation and residuals

`MotionCompensationKernel` receives a checked `PredictionBlock` of 8 or 16
samples. Two-tap: `ceil((a + b) / 2) = (a | b) - ((a ^ b) >> 1)`, with the byte shift
corrected to unsigned on the tested silicon.
Diagonal: `(a + b + c + d + 2) >> 2` from QACC. Bidirectional prediction
averages in one call. The board runs 123 motion cases before the benchmark.

### Code and memory placement

PIE assembly, predicted-slice bodies, and hot reconstruction, bit-reader, and
VLC helpers live in internal memory. The USB reader uses 10,000-byte chunks,
matching the CDC RX FIFO. The decoder borrows a complete start-code unit
directly from the input chunk. Only cross-chunk units use assembly storage.

### Performance target

At 400 MHz with 250 MHz PSRAM, 720x480 Main Profile/Main Level decode
sustains about 35 frames/s buffered on CPU0 and about 30 frames/s over USB.
These are regression targets for elementary-stream decode only.
