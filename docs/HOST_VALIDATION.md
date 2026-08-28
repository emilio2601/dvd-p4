# Host MPEG-2 validation

The host application decodes the exact elementary-video contract defined only
by `docs/MPEG2_SUBSET.md` to packed visible planar YUV420, compares it sample by
sample with a raw reference, and benchmark the portable decoder with hashing
disabled and enabled.

These are platform tools. File I/O, clocks, floating-point reporting, and raw
output do not enter the `no_std` codec crate.

## Raw output

```sh
cargo run --release -p dvd-p4-host -- \
  decode-m2v input.m2v decoded.yuv
```

Frames are written in normative presentation order. Each frame contains its
visible Y rows, then visible Cb rows, then visible Cr rows. Rows are tightly
packed. Macroblock-rounded columns, bottom padding, and allocator stride padding
are omitted. Success requires a complete supported elementary stream; either an
explicit sequence-end code or clean EOF after a complete frame ends it.

Raw files deliberately carry no dimensions or frame rate. Record those values
in the validation manifest and obtain them from `inspect-m2v` when needed.

## Black-box comparison

Generate the reference outside the repository with an independently installed
decoder. For example, an FFmpeg executable may be used only as a black-box
oracle under `docs/PROVENANCE.md`:

```sh
ffmpeg -hide_banner -loglevel error -i input.m2v \
  -an -pix_fmt yuv420p -f rawvideo -y reference.yuv
cargo run --release -p dvd-p4-host -- \
  compare-m2v input.m2v reference.yuv
```

The report contains sample count, differing-sample count and percentage,
maximum absolute error, MAE, RMSE, and PSNR for Y, Cb, Cr, and all planes. It
also rejects a short reference or samples remaining after the final frame.

The tool does not apply a pass threshold. An external decoder comparison is
behavioral evidence, not formal conformance. Applicable conformance material
must use its prescribed comparison procedure. A one-sample IDCT rounding
difference can invalidate an exact frame digest while remaining visible in the
reported distribution here.

Record the oracle name and version, executable digest, exact command, input
digest, output layout, coded picture order, presentation order, dimensions,
frame count, and applicable evidence facets in a local or checked-in
redistributable manifest. Oracle raw samples, hashes, and metrics are interpreted in
presentation order. Never commit restricted input or decoded derivatives.

## Benchmark

```sh
cargo run --release -p dvd-p4-host -- \
  benchmark-m2v input.m2v 5
```

The command reads the input once and reports that host read separately. It then
performs one unmeasured decoder warm-up followed by the requested number of
in-memory decode-only iterations and decode-plus-visible-SHA-256 iterations.
Reported throughput includes frame allocation and reconstruction but excludes
input file I/O. Benchmark results should record the host, Rust toolchain, build
profile, command, input digest, and whether thermal or power controls were used.

## Chunk-boundary validation

The public host pipeline accepts an explicit chunk size for tests and embedding.
Checked-in successful fixtures run whole, bytewise, around start-code boundaries,
and with a deterministic input-derived random partition. Partitioning must never
change events, frames, hashes, dimensions, or metrics.
