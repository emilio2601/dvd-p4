# dvd-p4

`dvd-p4` is an experimental DVD-Video player written from scratch in Rust,
exploring what a modern, lightweight player can look like on inexpensive
hardware. The player uses its own audio and video decoders on both desktops
and the ESP32-P4.

When the ESP32-P4 decodes a DVD, a connected computer reads the disc, displays
the picture, and plays the sound.

## Play a DVD

Build at the root:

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
Without a source, `play` selects the sole native optical drive. For several
candidates, select `/dev/srN` on Linux or `/dev/diskN` on macOS. Linux also
accepts `/dev/bsg/*` and `/dev/sg*`. `LINK` is a CDC ACM tty path or
`usb[:VVVV:PPPP[:SERIAL]]`. The P4 needs `playback-proxy` firmware; see
[firmware setup](platform/esp32p4/README.md).

`play` follows first-play commands. `--title N --chapter N` selects direct
entry; `--first-play` selects disc startup; `--audio N` selects audio.
`--null` checks video, audio, NAV, captions, and subpictures without output
devices. Select one title/chapter route. It runs at decode speed.
`--null-seconds N` limits video to 1–28800 seconds and reports 30-second
decode headroom (time left after decoding and disc reads). `--p4`,
`--end-chapter`, and speaker options need device playback.

## Kiosk

Linux: `./target/release/dvd-p4-host kiosk /dev/sr0`.
See [controls and limits](docs/KIOSK.md).

## Controls

Space pauses; J/L seek 10 seconds; Shift+J/L seek 60; Escape quits.
On a direct title, Left/Right change chapters, Home selects chapter 1, R
restarts it, and A changes audio. Menu arrows or pointer select a button;
Enter activates it; M opens the root menu. S, T, and C control subtitles
and captions. See [navigation](docs/DVD_NAVIGATION.md), [firmware setup](platform/esp32p4/README.md),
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
