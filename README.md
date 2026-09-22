# dvd-p4

`dvd-p4` is an experimental DVD-Video player written from scratch in Rust,
exploring what a modern, lightweight player can look like on inexpensive
hardware. It targets both desktop systems and the ESP32-P4, with an emphasis on
portability, correctness, and modest hardware requirements.

The core decoder is `no_std`. Platform crates own I/O and frame allocation. No
existing DVD, player, or codec source was inspected.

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

## Host commands

```sh
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
# Read titles, chapters, program chains, and cell ranges from an ISO:
cargo run --release -p dvd-p4-host -- inspect-dvd path/to/disc.iso
# Host decode from an ISO or a connected drive:
cargo run --release -p dvd-p4-host -- play iso:path/to/disc.iso --first-play
cargo run --release -p dvd-p4-host -- play usb --chapter 1
# P4 decode from an ISO or drive; LINK is a tty path or usb[:VVVV:PPPP]:
cargo run --release -p dvd-p4-host -- play iso:path/to/disc.iso --p4 LINK
cargo run --release -p dvd-p4-host -- play /dev/bsg/1:0:0:0 --p4 LINK --title 1 --chapter 9
```

Without `--p4`, the host decodes and displays the disc. With `--p4`, the P4
decodes and the host supplies drive I/O and A/V output. A Linux drive can use
`/dev/bsg/*`, `/dev/sg*`, or `/dev/sr*`. A USB Bulk-Only drive can use `usb` or
`usb:VVVV:PPPP[:SERIAL]`.

Host playback uses Left/Right for chapters, Home for chapter 1, R to restart the
current chapter, A to cycle supported audio tracks, and Escape to quit.
Both local playback modes use Space to pause/resume, J/L to seek by 10 seconds, and
Shift+J/L to seek by 60 seconds. Seeking while paused shows a preview and
keeps playback paused. See [pause and seeking](docs/DVD_NAVIGATION.md) for limits.
A track change holds the picture briefly and resumes at the same timestamp.
`--audio N` selects an IFO audio track
(default 1). Both playback paths accept 48 kHz AC-3 with up to six channels,
or 16-bit stereo LPCM. Local playback selects 5.1 when the macOS device
reports a supported speaker layout; otherwise it falls back to stereo.
Use `--speaker-map FL,FR,FC,LFE,SL,SR` for an explicit device channel order,
or `--stereo` to force downmix. See `docs/TESTING.md` for limits.

Host playback with `--first-play` uses arrows, Enter, and the mouse for DVD buttons.
Use M for the root menu, S to cycle title subtitles, T to toggle them, and Escape
to quit. C cycles closed captions off/CC1–CC4. Subtitle off still permits
forced captions on the selected track. See [closed captions](docs/DVD_NAVIGATION.md)
for the supported DVD packet and timing subset. See [menu support](docs/DVD_NAVIGATION.md)
for the supported command and presentation subset.

See [testing](docs/TESTING.md) for decoder commands and device probes.

## Documents

- `docs/ARCHITECTURE.md`: crate and memory boundaries, MPEG-2 subset
- `docs/MPEG2.md`: video decoder equations and clause map
- `docs/AUDIO_FORMATS.md`: LPCM, AC-3, MP2 contracts and sources
- `docs/DVD_NAVIGATION.md`: UDF, Program Stream, IFO, menus, seeking, subtitles, captions
- `docs/COMPANION.md`: proxy wire format and runtime rules
- `docs/TESTING.md`: fixtures, commands, and evidence rules
- `docs/PROVENANCE.md`: permitted implementation inputs
- `platform/esp32p4/README.md`: firmware build and board tests
- `AGENTS.md`: rules for coding agents
