# dvd-p4

`dvd-p4` is an experimental DVD-Video player written from scratch in Rust for
desktop systems and the ESP32-P4. The portable MPEG-2 and media contracts are
`no_std`; platform applications own I/O, allocation policy, clocks, threads,
logging, and devices.

The MPEG-2 elementary-stream decoder supports the contract in
`docs/MPEG2_SUBSET.md`. On the measured ESP32-P4, the optimized decoder has
reached real-time decoding of a bounded representative 24 fps I/P/B GOP on one
400 MHz application core. That result excludes program-stream demultiplexing,
navigation, audio, storage, and display transfer; see
`docs/ESP32P4_PERFORMANCE.md` for the exact boundary. The ESP package selects
that kernel bundle through its default `realtime` feature; `serial-stream` adds
the host-fed validation and timing harness.

## Host commands

```sh
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p dvd-p4-host -- inspect-m2v path/to/stream.m2v
cargo run --release -p dvd-p4-host -- decode-m2v input.m2v output.yuv
cargo run --release -p dvd-p4-host -- compare-m2v input.m2v reference.yuv
cargo run --release -p dvd-p4-host -- benchmark-m2v input.m2v 5
```

The isolated ESP package and its build, run, and hardware-benchmark commands are in
`platform/esp32p4/README.md`.

## Current roadmap

The elementary-video correctness and one-core throughput gates are complete
for the declared subset and bounded benchmark. The next player-level work is:

1. add program-stream/PES routing and timestamps;
2. integrate storage and display while measuring the remaining ESP budget;
3. add audio, DVD filesystem/IFO/navigation, and subpicture support; and
4. broaden authored-material coverage and treat MPEG-1 compatibility,
   reserved extensions, and damaged-stream recovery as explicit contract
   changes.

## Documentation

- `docs/MPEG2_SUBSET.md`: authoritative accepted decoder contract
- `docs/MPEG2_REFERENCES.md`: authorized H.262 edition and clause map
- `docs/MPEG2_DECODER_DESIGN.md`: current syntax, reconstruction, and ownership
  invariants
- `docs/MPEG2_IDCT.md`: scalar and Q15 numerical contracts
- `docs/MPEG2_FIELD_PICTURES.md`: paired-field assembly and reconstruction
- `docs/ARCHITECTURE.md`: crate, streaming, and memory boundaries
- `docs/TESTING.md`: fixtures, hashes, oracle comparisons, and fuzzing
- `docs/PROVENANCE.md`: mandatory source-provenance rules
- `docs/TOOLCHAINS.md`: pinned host and ESP versions
- `docs/ESP32P4_OPTIMIZATIONS.md`: retained ESP kernel and layout decisions
- `docs/ESP32P4_PERFORMANCE.md`: current one-core evidence and limitations
