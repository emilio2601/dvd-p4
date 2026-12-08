# ESP32-P4 platform package

This Rust `std` package targets `riscv32imafc-esp-espidf`. Run Cargo from
`platform/esp32p4`. See [MPEG-2](../../docs/MPEG2.md) and
[companion](../../docs/COMPANION.md) for decode and wire rules.

## Play a DVD

The P4 decodes video and audio. A connected computer reads the disc or ISO,
displays the picture, and plays the sound. Use the board’s UART bridge for
flashing and logs, and its native USB port for playback.

**1. Flash the board.** Start in the repository root. Replace
`/path/to/uart-bridge` with the bridge’s serial device. Cargo builds the
`playback-proxy` firmware and flashes it with the [project runner](scripts/flash.sh).

```sh
cd platform/esp32p4
export ESPFLASH_PORT=/path/to/uart-bridge
cargo run --release --locked --features playback-proxy
```

The firmware targets the rev-3.1 board (16 MiB flash, 32 MiB PSRAM).
It uses Rust nightly-2026-07-29 with `rust-src`, `ldproxy`, and ESP-IDF v6.1.
To build without flashing, use `cargo build` with the same flags.

**2. Start playback.** Connect the native USB port to the computer and run
the host player from the repository root. Build host and firmware from the
same checkout.

```sh
cd ../..
cargo build --release --locked -p dvd-p4-host
./target/release/dvd-p4-host play --p4 usb
```

For an ISO, use `./target/release/dvd-p4-host play disc.iso --p4 usb`.
Playback follows the disc’s startup commands. See the [CLI reference](../../docs/CLI.md)
for drive selection, USB links, titles, and controls.

## Encrypted discs

The firmware reads CSS keys at build time. For an encrypted ISO, supply
title keys and their sector ranges. For a physical disc, you can build
with a private player key. From `platform/esp32p4`, with `ESPFLASH_PORT`
set to the UART bridge, run both commands.

```sh
python3 scripts/build-css.py --player-key-file ~/Documents/css.txt
scripts/flash.sh target/riscv32imafc-esp-espidf/release/dvd-p4-esp32p4
```

The key file takes five hex bytes per line.
The script uses the first entry by default. Use `--player-index N` to select
another, counting from zero. Keep the resulting image private.
See [CSS key configuration](../../docs/CSS.md#key-supply) for all three key inputs.

## Diagnostics

Monitor UART0 from `platform/esp32p4`. Playback logs progress every 300
pictures and prints `AV_COMPLETE` at title end.

```sh
espflash monitor --port "$ESPFLASH_PORT" \
  --elf target/riscv32imafc-esp-espidf/release/dvd-p4-esp32p4
```

| Cargo feature | Use |
| --- | --- |
| None | At the UART prompt, use `help`, `mem`, or `decode INPUT.m2v [ITERATIONS]` (ESP-IDF VFS path). |
| `usb-test` | Stream MPEG-2 to the board over native USB. See the commands below. |
| `mmc-proxy` | Check drive reads at LBAs 0 and 256. On the host, run `dvd-p4-host serve LINK DRIVE`. |
| `playback-timing` | Report decode and overlay times every 30 pictures. |
| `playback-frame-budget` | Report coded work every 300 pictures. |

To run a USB test, flash with `--features usb-test` and use the native USB
serial device for `PORT`. The benchmark accepts up to 1 MiB.

```sh
python3 scripts/usb-stream.py PORT INPUT.m2v --min-fps 24
python3 scripts/usb-stream.py PORT --self-test
python3 scripts/usb-stream.py PORT INPUT.m2v --benchmark-iterations 5
```

Lint a mode with `cargo clippy --release --locked --features FEATURE -- -D warnings`.
Omit `--features FEATURE` for the default build. To summarize a playback log,
run `python3 tools/playback/p4_cadence.py UART_LOG` from the repo root.

## Decoder notes

CPU0 decodes and CPU1 handles USB. The firmware keeps frame and stream
buffers in PSRAM and reserves 32 KiB of internal memory for system and DMA
allocations. See [board configuration](sdkconfig.defaults) for memory and
stack settings and [DVD navigation](../../docs/DVD_NAVIGATION.md) for route limits.

When audio is playing, the P4 sends one picture in four, three, or two
below 6,000, 12,000, or 24,000 queued audio frames, respectively. With an
empty queue, before audio starts, after audio ends, or on a silent route,
it sends every picture. It also sends every picture at or above 24,000 frames.

The scalar MPEG-2 kernels are the reference for the P4’s PIE instructions.
The kernels follow H.262 (02/2000), clauses 4.1, 6.1.3, 6.2.5–6.2.6,
6.3.10–6.3.11, 6.3.17–6.3.18, 7.2–7.6, Annex A, and Annex B tables
B.1, B.3–B.4, B.9–B.10, B.12–B.16. See the [decoder equations](../../docs/MPEG2.md),
Espressif’s [PIE guide](https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/SKILL.md),
and its [instruction list](https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/references/instructions.md).
