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
```

The isolated ESP package and commands are in `platform/esp32p4`.

## Project notes

- `docs/MPEG2_SUBSET.md`: authoritative current decoder contract
- `docs/ARCHITECTURE.md`: crate and memory boundaries
- `docs/TESTING.md`: fixtures, differential tests, and hardware checks
- `docs/MPEG2_REFERENCES.md`: authorized specification and clause index
- `docs/MPEG2_DECODER_DESIGN.md`: current syntax, reconstruction, and frame
  ownership
- `docs/TOOLCHAINS.md`: pinned host and ESP versions
- `docs/PROVENANCE.md`: mandatory clean-room rules
- `docs/ESP32P4_OPTIMIZATIONS.md`: retained ESP-specific optimizations
- `docs/ESP32P4_PERFORMANCE.md`: one-core measurements and limitations
- `docs/USB_STREAMING.md`: live host-to-ESP elementary-stream transport
