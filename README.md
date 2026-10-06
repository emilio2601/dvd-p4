# dvd-p4

`dvd-p4` is an experimental DVD-Video player written from scratch in Rust,
exploring what a modern, lightweight player can look like on inexpensive
hardware. It targets both desktop systems and the ESP32-P4, with an emphasis on
portability, correctness, and modest hardware requirements.

## Play a DVD

Build from the repository root:

```sh
cargo build --release --locked -p dvd-p4-host
```

| Source | Decoder | Command |
| --- | --- | --- |
| ISO | Host | `./target/release/dvd-p4-host play iso:/path/to/disc.iso` |
| Optical drive | Host | `./target/release/dvd-p4-host play` |
| Optical drive | Host decode check | `./target/release/dvd-p4-host play /dev/sr0 --null --title 1 --chapter 1` |
| ISO | ESP32-P4 | `./target/release/dvd-p4-host play iso:/path/to/disc.iso --p4 LINK` |
| Optical drive | ESP32-P4 | `./target/release/dvd-p4-host play --p4 LINK` |

A path ending in `.iso` selects an image. Use `iso:PATH` for another extension.
Without a source, `play` selects the sole USB storage candidate and checks
that it is an optical drive. For several candidates, use
`usb:VVVV:PPPP[:SERIAL]`. Linux also accepts a drive path such as
`/dev/bsg/1:0:0:0`. `LINK` is a CDC ACM tty path or
`usb[:VVVV:PPPP[:SERIAL]]`. The P4 needs `playback-proxy` firmware; see
[firmware setup](platform/esp32p4/README.md).

`play` follows first-play commands. `--title N --chapter N` selects direct
entry; `--first-play` selects disc startup; `--audio N` selects audio.
`--null` replaces audio/video devices with checks of video, audio, NAV,
captions, and selected subpictures. It runs at decode speed and reports
counts. Select a title/chapter for title content; use automatic output
settings and a complete route.
`--null-seconds N` limits video duration to 1–28800 seconds and reports
30-second decode headroom: playback time left after decoding and disc reads.
Use `--p4`, `--end-chapter`, and speaker options with device playback.

## Controls

Space pauses; J/L seek 10 seconds; Shift+J/L seek 60; Escape quits.
On a direct title, Left/Right change chapters, Home selects chapter 1, R
restarts it, and A changes audio. Menu arrows or pointer select a button;
Enter activates it; M opens the root menu. S, T, and C control subtitles
and captions. Host and P4 controls, standard-input commands, and limits are
in [navigation](docs/DVD_NAVIGATION.md), [firmware setup](platform/esp32p4/README.md),
and [audio formats](docs/AUDIO_FORMATS.md).

## Check and develop

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run --release -p dvd-p4-host -- inspect-dvd path/to/disc.iso
```

The root toolchain pins Rust 1.98.0; firmware pins nightly-2026-07-29 and
ESP-IDF v6.1. Run firmware Cargo commands from `platform/esp32p4`.
See [testing](docs/TESTING.md) for commands, [provenance](docs/PROVENANCE.md)
for permitted inputs, and [architecture](docs/ARCHITECTURE.md) for crate
boundaries.
