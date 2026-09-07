# dvd-p4

`dvd-p4` is an experimental DVD-Video player written from scratch in Rust,
exploring what a modern, lightweight player can look like on inexpensive
hardware. It targets both desktop systems and the ESP32-P4, with an emphasis on
portability, correctness, and modest hardware requirements.

The core decoder is `no_std`. I/O and frame allocation live in the platform
crates.

## Host

```sh
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p dvd-p4-host -- inspect-m2v path/to/stream.m2v
cargo run --release -p dvd-p4-host -- decode-m2v input.m2v output.yuv
cargo run --release -p dvd-p4-host -- compare-m2v input.m2v reference.yuv
cargo run --release -p dvd-p4-host -- benchmark-m2v input.m2v 5
# Cross-platform default audio and window/EGL deployment probes:
cargo run --release -p dvd-p4-host -- probe-audio
cargo run --release -p dvd-p4-host -- probe-video
# Linux optical-drive identification (BSG v4, SG v3, or sr block device):
cargo run --release -p dvd-p4-host -- probe-drive /dev/bsg/1:0:0:0
# Unified version-2 drive and A/V companion:
cargo run --release -p dvd-p4-host -- play LINK_DEVICE /dev/bsg/1:0:0:0
```

The player-facing host companion is the same executable. Its portable service
boundary and first K3 backend profile are described in
[`docs/HOST_COMPANION.md`](docs/HOST_COMPANION.md).

The isolated ESP package and commands are in `platform/esp32p4`.

## Project notes

- `docs/MPEG2_SUBSET.md`: authoritative current decoder contract
- `docs/ARCHITECTURE.md`: crate and memory boundaries
- `docs/DVD_VIDEO_MVP.md`: planned disc-to-HDMI A/V vertical slice
- `docs/MMC_DESIGN.md`: portable MMC, drive-probe, and M0 RPC boundary
- `docs/UDF_DESIGN.md`: constrained UDF 1.02 reader and clause map
- `docs/MPEG_PS_DESIGN.md`: bounded Program Stream parser and clause map
- `docs/TESTING.md`: fixtures, differential tests, and hardware checks
- `docs/MPEG2_REFERENCES.md`: authorized specification and clause index
- `docs/MPEG2_DECODER_DESIGN.md`: current syntax, reconstruction, and frame
  ownership
- `docs/TOOLCHAINS.md`: pinned host and ESP versions
- `docs/PROVENANCE.md`: mandatory clean-room rules
- `docs/ESP32P4_OPTIMIZATIONS.md`: retained ESP-specific optimizations
- `docs/USB_STREAMING.md`: live host-to-ESP elementary-stream transport
