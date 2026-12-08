# dvd-p4

`dvd-p4` is an experimental DVD-Video player written from scratch in Rust,
exploring what a modern, lightweight player can look like on inexpensive
hardware. The player uses its own audio and video decoders on both desktops
and the ESP32-P4.

When the ESP32-P4 decodes a DVD, a connected computer reads the disc, displays
the picture, and plays the sound.

## Play a DVD

Build the host player from the repository root with Rust 1.98.0. On Debian
or Ubuntu, install `libasound2-dev` and `pkg-config` first.

```sh
cargo build --release --locked -p dvd-p4-host
```

With a DVD in your optical drive, start playback on macOS or Linux.

```sh
./target/release/dvd-p4-host play
```

To play a disc image, give its path.

```sh
./target/release/dvd-p4-host play disc.iso
```

For ESP32-P4 playback, flash the [playback firmware](platform/esp32p4/README.md),
connect the board over USB, and select it as the decoder.

```sh
./target/release/dvd-p4-host play --p4 usb
```

Use the arrow keys and Enter in disc menus. Space pauses or resumes playback.
J and L seek back or forward 10 seconds. Escape quits.

## Documentation

- [CLI reference](docs/CLI.md) for drive selection, titles, chapters, audio tracks, and playback controls.
- [Linux kiosk](docs/KIOSK.md) for a dedicated player.
- [Architecture](docs/ARCHITECTURE.md), [audio formats](docs/AUDIO_FORMATS.md), and [DVD navigation](docs/DVD_NAVIGATION.md) for the playback internals.
- [Testing](docs/TESTING.md) and [source provenance](docs/PROVENANCE.md) for development.

## License

The project’s original code is available under the [MIT License](LICENSE).
