# ESP32-P4 platform package

This isolated Rust `std` application targets `riscv32imafc-esp-espidf` through
ESP-IDF. It is excluded from the root workspace so host checks do not require
Espressif's SDK or toolchain. Run every embedded Cargo command from this
directory so Cargo discovers the local target, nightly, linker, and runner.

The portable codec retains scalar correctness references. This package owns
PSRAM allocation, the recycling frame pool, PIE kernels, cycle measurement,
native-USB testing, logging, and target-specific code placement. The
retained kernel contracts are documented in
`../../docs/ESP32P4_OPTIMIZATIONS.md`.

## Target configuration

Toolchain and dependency versions are pinned in `../../docs/TOOLCHAINS.md` and
the package lockfiles.

The reference rev-3.1 module has a 400 MHz CPU, 16 MiB flash, and 32 MiB x16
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
ESPFLASH_PORT=/dev/serial/by-id/YOUR_UART_BRIDGE \
  cargo run --release --locked
```

The configured runner flashes 16 MiB DIO at 80 MHz through the ESP-IDF-pinned
`esptool` image converter. Set the UART bridge explicitly so the loader cannot
mistake the application's USB-OTG CDC data endpoint for the ROM loader:

```sh
ESPFLASH_PORT=/dev/serial/by-id/YOUR_UART_BRIDGE cargo run --release --locked
```

The wrapper writes the project-built bootloader and partition table, and stamps
the application for the configured ESP32-P4 revision range (3.01 through 3.99).
This avoids an `espflash 4.5.0` conversion bug observed on rev-3.1 hardware,
where a merged application was incorrectly limited to revisions 0.00 through
1.99. Run the following separately when a UART monitor is needed:

```sh
espflash monitor --port PORT \
  --elf target/riscv32imafc-esp-espidf/release/dvd-p4-esp32p4
```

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

Build and flash the server from this directory, supplying the UART bridge as
shown above:

```sh
cargo build --release --locked --features usb-test
ESPFLASH_PORT=/dev/serial/by-id/YOUR_UART_BRIDGE \
  cargo run --release --locked --features usb-test
```

Application logs are on UART0 in this mode. The runner exits after flashing, so
the USB-OTG CDC data endpoint is free for the host sender.

Then use the USB-OTG CDC device (default Espressif VID/PID `303a:4001`) from the
host. On macOS, use the `/dev/cu.*` path rather than `/dev/tty.*`:

```sh
python3 scripts/usb-stream.py /dev/cu.usbmodemXXXX INPUT.m2v \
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
  --benchmark-iterations 5
```

The sender verifies the FNV-1a-64 transport guard. The result reports
`cycles_per_frame` and `fps`; USB transfer and the untimed oracle/warm-up
decodes are excluded.

## M0 remote drive

`mmc-proxy` replaces the one-way stream test protocol with the frozen binary
drive-RPC profile. It connects to the host companion, probes the remote optical
drive, and reads physical LBAs 0 and 256 through the portable 2048-byte block
device. UART0 records the capacity, sector prefixes, and FNV-1a-64 digests; the
USB-OTG CDC interface remains binary-only.

```sh
cargo build --release --locked --features mmc-proxy
```

On K3, run the companion against the stable P4 and BSG paths after flashing:

```sh
sudo /tmp/dvd-p4-host serve \
  /dev/serial/by-id/usb-Espressif_Systems_Espressif_Device_123456-if00 \
  /dev/bsg/1:0:0:0
```

`usb-test` and `mmc-proxy` intentionally cannot be enabled together because
they assign incompatible protocols to the same CDC byte stream.

## Version-2 playback proxy

`playback-proxy` selects the provisional unified companion protocol. Its
`RemoteMmcTransportV2` retains one synchronous drive request while accepting
asynchronous credit and audio-clock messages, so adding A/V transmission does
not change the storage boundary. The current firmware negotiates v2, probes the
remote drive, mounts UDF, requires `VIDEO_TS.IFO` and `VTS_01_0.IFO`, and reads
the contiguous `VTS_01_1.VOB` through `VTS_01_9.VOB` first-title set. It
associates video PES timestamps with decoder picture-source offsets, decodes
frames in presentation order, and sends tightly packed visible YUV420 under
receiver credit. Its bounded packing scratch is one protocol frame; coded frame
padding stays on the P4.

DVD LPCM parsing is still provenance-gated. Until that parser lands, this
feature sends bounded synthetic silence through the audio queue, derived from
the decoded video timeline. This keeps the rendered-sample master clock moving
for physical video tests without pretending to decode disc audio. The resulting
path is a video-only integration milestone, not M2/M3 audio acceptance. It also
still selects a numbered title VOB set by UDF path rather than IFO cells. A
presentation-timestamp regression inside the VOB set, such as a cell boundary,
opens a new A/V epoch rather than restarting the title.

Both proxy features treat a link or protocol failure as the end of the session:
the firmware waits for the active CDC DTR generation to end, discards stale
input, and renegotiates only on the replacement connection. Media failures
retry on the same session every two seconds. A write stalls for up to ten
seconds before the link is declared dead, matching the companion's timeout.

```sh
cargo build --release --locked --features playback-proxy
```

After flashing, run the K3 companion in its existing Weston session:

```sh
XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-kiosk \
  /tmp/dvd-p4-host-av play \
  /dev/serial/by-id/usb-Espressif_Systems_Espressif_Device_123456-if00 \
  /dev/bsg/1:0:0:0
```

The configured runner generates the application with pinned ESP-IDF tooling and
validates the ESP32-P4 revision range before flashing the matching project
bootloader and partition table.

## Verification

The platform-specific static check is:

```sh
cargo clippy --release --locked -- -D warnings
cargo clippy --release --locked --features usb-test -- -D warnings
cargo clippy --release --locked --features mmc-proxy -- -D warnings
cargo clippy --release --locked --features playback-proxy -- -D warnings
```

Run the root workspace checks and the separate fuzz-workspace compile described
in `../../AGENTS.md` as well.
