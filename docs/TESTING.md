# Testing and validation

## Layers

1. Unit tests cover bit/start-code boundaries, VLC properties, predictors,
   inverse quantization, mismatch control, IDCT, motion, and ownership kernels.
2. Tiny independently constructed streams cover positive, negative, and exact
   error-position behavior.
3. Official applicable conformance inserts are kept locally under
   `testdata/restricted/` and never committed or uploaded as artifacts.
4. Larger generated DVD-resolution streams carry pinned commands, executable
   identities, and black-box oracle evidence.
5. Successful and malformed streams are exercised with whole, bytewise,
   start-code-boundary, and deterministic input-derived chunking.
6. Hardware parity and performance runs reuse the same inputs and invariants.

Fixtures must remain independent of production tables and algorithms. The
fixture recipes under `testdata/generated/recipes/` and the manifests under
`testdata/manifests/` record that boundary. All oracle use follows
`docs/PROVENANCE.md`.

## Visible-frame hashes

Plane geometry follows **ITU-T Recommendation H.262 (02/2000), second
edition**, clauses 6.1.1.2, 6.1.1.8, and 6.1.3. SHA-256 follows **NIST FIPS
180-4**. The standards remain external:

- <https://www.itu.int/rec/T-REC-H.262-200002-S/en>
- <https://doi.org/10.6028/NIST.FIPS.180-4>

A frame hash contains only these bytes:

1. visible Y samples, row by row and left to right;
2. visible Cb samples in the same order; and
3. visible Cr samples in the same order.

Accepted 4:2:0 chroma dimensions are half the visible luma dimensions. Coded
macroblock padding, stride padding, dimensions, plane labels, delimiters, and
presentation metadata are excluded. Frame pictures and coded fields are named
separately in coded order; complete-frame hash evidence is identity-keyed in
normative presentation order.

The `mpeg2` crate's optional `visible-hash` feature uses RustCrypto `sha2` 0.11
without default features, preserving `no_std`. Hashing is an explicit operation
on a completed borrowed frame; the streaming decoder does not hash
automatically. Platforms can therefore measure reconstruction without hashing
or choose a lighter diagnostic without changing decoded pixels.

Exact hashes are regression evidence. Black-box comparison reports differing
samples, maximum absolute error, MAE, RMSE, and PSNR per plane and overall,
without silently choosing a tolerance. Applicable conformance vectors retain
their prescribed comparison procedure rather than being converted into generic
hash or pixel-threshold tests.

## Manifest contract

Every manifest records stream identity, tagged source provenance,
redistribution classification, supported-subset expectations, coded and output
orders, frame count, and one or more composable evidence facets:

```text
stream path and SHA-256
source kind and its applicable manual or tool-generated provenance fields
machine-readable coded-picture and presentation-frame orders
ordered video events and typed errors with exact positions
presentation-order visible dimensions, hashes, and pixel metrics
optional aggregate decoder-output digest
oracle identity, command, output digest, and metrics when applicable
licence and redistribution classification
```

The host manifest integration test requires exactly one manifest for every
tracked `.hex` or `.m2v` under `testdata/generated/streams/` and
`testdata/generated/malformed/`. It rejects unknown, duplicate, incomplete, or
cross-facet-inconsistent fields, verifies encoded input digests, and checks
parser traces, ordered events, errors, identity-keyed hashes, aggregate output,
and oracle evidence independently.

Generated streams and manifests may run in public CI. Restricted vectors run
only in a separately provisioned job and must never be uploaded as artifacts.

## Host tools

File I/O, clocks, raw output, and floating-point reporting belong to the host
application rather than the `no_std` codec.

Write tightly packed, presentation-order visible YUV420 with:

```sh
cargo run --release -p dvd-p4-host -- \
  decode-m2v input.m2v decoded.yuv
```

Raw output carries no dimensions or frame rate; obtain them from `inspect-m2v`
and record them with the evidence. Success requires a complete supported
elementary stream ending with `sequence_end_code` or accepted clean EOF after
a complete frame.

Compare against a separately installed decoder used only as a black-box oracle:

```sh
ffmpeg -hide_banner -loglevel error -i input.m2v \
  -an -pix_fmt yuv420p -f rawvideo -y reference.yuv
cargo run --release -p dvd-p4-host -- \
  compare-m2v input.m2v reference.yuv
```

Record the oracle name/version, executable digest, exact command, input digest,
output layout, coded and presentation order, dimensions, frame count, and
outcome. Never commit restricted input or decoded derivatives. Oracle output is
behavioral evidence, not implementation guidance or formal conformance.

Benchmark the in-memory decoder with:

```sh
cargo run --release -p dvd-p4-host -- \
  benchmark-m2v input.m2v 5
```

The host read is reported separately. One untimed warm-up precedes decode-only
and decode-plus-visible-hash iterations. Record host, Rust toolchain, build
profile, command, input digest, and relevant thermal/power controls.

## Fuzzing

The separate `fuzz/` workspace contains bounded parser and complete-decoder
targets. Both compare whole input with one-byte and deterministic variable
partitions; changes in ordered formats, frames, stream ends, hashes, metadata,
allocation observations, or error diagnostics fail in addition to crashes and
panics. `fuzz/README.md` contains the run commands. Generated corpora and crash
artifacts remain gitignored; record bounded manual campaigns with a `Test:`
trailer.
