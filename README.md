# dvd-p4

`dvd-p4` is an experimental DVD-Video player written from scratch in Rust,
exploring what a modern, lightweight player can look like on inexpensive
hardware. It targets both desktop systems and the ESP32-P4, with an emphasis on
portability, correctness, and modest hardware requirements.

## Play a DVD

Build the host program from the repository root:

```sh
cargo build --release --locked -p dvd-p4-host
```

Choose the DVD source and decoder:

| DVD source | Decoder | Command |
| --- | --- | --- |
| ISO image | Computer | `./target/release/dvd-p4-host play iso:/path/to/disc.iso` |
| DVD drive | Computer | `./target/release/dvd-p4-host play` |
| ISO image | ESP32-P4 | `./target/release/dvd-p4-host play iso:/path/to/disc.iso --p4 LINK` |
| DVD drive | ESP32-P4 | `./target/release/dvd-p4-host play --p4 LINK` |

`play` treats a path that ends in `.iso` as an image. Use `iso:PATH` if the
image has a different file extension.

With no source, `play` selects a USB drive if it is the only USB storage
candidate. Playback then checks that it is an optical drive. If several USB
storage devices match, specify `usb:VVVV:PPPP[:SERIAL]`. On Linux, you can also
use a drive path such as `/dev/bsg/1:0:0:0`. `LINK` is the P4 connection: a CDC
ACM tty path or `usb[:VVVV:PPPP[:SERIAL]]`. The P4 must have playback firmware;
see the [ESP32-P4 setup](platform/esp32p4/README.md).

`play` follows the DVD's first-play commands by default. The disc can open a
menu or start a title. Use `--title N --chapter N` to start at a chapter
directly. `--first-play` also selects the authored startup path. `--audio N`
selects the initial audio track.

### Controls

With either decoder, Space pauses playback, J/L seek by 10 seconds, and
Shift+J/L seek by 60 seconds. In direct title playback, Left/Right change
chapters, Home selects chapter 1, R restarts the chapter, and A changes audio
tracks. Escape quits.

With host decoding on a menu, use arrows or the mouse and Enter for
menu buttons. M opens the root menu; S, T, and C control subtitles and
captions. With P4 decoding, S, T, and C also work in the video window. Enter
activates the default menu button. P4 menu arrows, pointer input, and M are
not connected. The P4 host terminal also accepts `pause`, `seek SECONDS`,
`chapter N`, `audio N`, and `subtitle N`.

See [DVD navigation and controls](docs/DVD_NAVIGATION.md) for seek and menu
limits. See [audio formats](docs/AUDIO_FORMATS.md) for supported tracks and
speaker options.

## Test and inspect

```sh
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run --release -p dvd-p4-host -- inspect-dvd path/to/disc.iso
```

See [testing](docs/TESTING.md) for decoder commands and device probes.

## Development

The core decoder is `no_std`. Platform crates own I/O and frame allocation.
No existing DVD, player, or codec source was inspected. See
[source provenance](docs/PROVENANCE.md) for the implementation rules.

## Toolchain pins

Host workspace (`rust-toolchain.toml`):

| Component | Version |
| --- | --- |
| Rust / Cargo | 1.98.0 |
| Rust edition | 2024 |
| MSRV | 1.98 |
| Components | rustfmt, clippy |

ESP32-P4 firmware (run Cargo from `platform/esp32p4`):

| Component | Version |
| --- | --- |
| Rust compiler | nightly-2026-07-29 (`rustc 1.99.0-nightly`) |
| Rust component | rust-src |
| Target | riscv32imafc-esp-espidf |
| ESP-IDF | v5.5.3 |
| esp-idf-svc | 0.52.1 |
| esp-idf-sys | 0.37.2 |
| esp_tinyusb | 2.2.1 |
| TinyUSB component | 0.21.0~1 |
| embuild | 0.33 |
| cargo-generate | 0.23.14 |
| ldproxy | 0.3.5 |
| espflash | 4.5.0 |
| esptool.py (ESP-IDF env) | 4.12.0 |

`platform/esp32p4/components_esp32p4.lock` pins both USB components. Upgrade
`esp-idf-sys`, ESP-IDF, the nightly, or a USB component only as one change
with a clean `usb-test` build and a board self-test. The nightly pin avoids an
ESP-IDF `std`/`libc` mismatch around `AT_FDCWD`.

## Firmware build prerequisites

Firmware builds need Clang/libclang, CMake, Python 3, `cargo-generate`,
`ldproxy`, and `espflash`. The ESP-IDF Python environment supplies
`esptool.py`. Check it with
`platform/esp32p4/.embuild/espressif/python_env/idf5.5_py3.13_env/bin/python3
-m esptool version`. Check the nightly with
`rustup run nightly-2026-07-29 rustc --version --verbose`. Check the rest:

```sh
rustc --version --verbose; cargo --version --verbose; cargo generate --version
cargo install --list | grep -E 'cargo-generate|ldproxy|espflash'
espflash --version; clang --version; cmake --version; python3 --version
```

`platform/esp32p4/components/dvd_p4_tinyusb/tinyusb_shim.c` works around the
`esp-idf-sys` TinyUSB bindgen include mismatch. Its interface can change.

## Documents

- `docs/ARCHITECTURE.md`: crate and memory boundaries, MPEG-2 subset
- `docs/MPEG2.md`: video decoder equations and clause map
- `docs/AUDIO_FORMATS.md`: LPCM, AC-3, MP2, DTS contracts and sources
- `docs/DVD_NAVIGATION.md`: UDF, Program Stream, IFO, menus, seeking, subtitles, captions
- `docs/COMPANION.md`: proxy wire format and runtime rules
- `docs/TESTING.md`: fixtures, commands, and evidence rules
- `docs/PROVENANCE.md`: permitted implementation inputs
- `platform/esp32p4/README.md`: firmware build and board tests
- `AGENTS.md`: rules for coding agents
