# dvd-p4

`dvd-p4` is an experimental DVD-Video player written from scratch in Rust,
exploring what a modern, lightweight player can look like on inexpensive
hardware. It targets both desktop systems and the ESP32-P4, with an emphasis on
portability, correctness, and modest hardware requirements.

The decoder and media contracts are `no_std`; platform applications use `std`
and own I/O, threads, clocks, logging, and frame allocation.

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

- `docs/PLAN.md`: milestones and acceptance gates
- `docs/MPEG2_SUBSET.md`: authoritative current decoder contract
- `docs/ARCHITECTURE.md`: crate and memory boundaries
- `docs/TESTING.md`: fixtures, differential tests, and hardware checks
- `docs/MPEG2_REFERENCES.md`: authorized specification and clause index
- `docs/MPEG2_PROGRESSIVE_P_PICTURES.md`: current P-picture syntax, prediction,
  and reference ownership
- `docs/MPEG2_OUTPUT.md`: decoded-frame ownership and presentation events
- `docs/TOOLCHAINS.md`: pinned host and ESP versions
- `docs/PROVENANCE.md`: mandatory clean-room rules
- `docs/HOST_VALIDATION.md`: raw output, pixel comparison, and benchmarks
