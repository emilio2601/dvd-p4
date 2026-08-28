# Testing and vector workflow

## Layers

1. Unit tests for bit boundaries, start-code boundaries, VLC prefix properties,
   predictors, inverse quantization, mismatch control, IDCT, and motion kernels.
2. Tiny deterministic generated streams, beginning at 16x16 and 32x32.
3. Official/applicable MPEG-2 conformance inserts stored locally under
   `testdata/restricted/`.
4. Larger generated DVD-resolution streams with pinned commands and oracles.
5. Malformed/truncated streams and randomized chunking.
6. Hardware parity and performance runs using the same manifests.

## Picture hash definition

Frame pictures and individual coded fields are identified separately in coded
order; complete frames are identified in normative presentation order.
Expected-frame lists, decoder-output digests, oracle-output digests,
and pixel metrics use presentation order. Hash only visible samples, row by row:
all Y rows, then Cb rows, then Cr rows. Exclude stride padding. Record visible
size, chroma format, bit depth, and SHA-256. Optional per-plane CRC-32 values
support a lighter embedded diagnostic path.

The SHA-256 input contains only sample bytes: no row delimiters, plane labels,
dimensions, or metadata. For 4:2:0, visible chroma dimensions are half the
visible luma dimensions. Macroblock-rounded columns and rows are coded padding
and are excluded even when reconstruction wrote non-zero samples there.

Exact oracle hashes are regression tests. Cross-decoder validation reports
per-plane differing samples, maximum absolute error, MAE, RMSE, and PSNR without
silently choosing a pass threshold. Standards conformance tests use their
specified comparison/tolerance procedure; they are not silently converted into
exact-hash or generic pixel-tolerance tests.

## Manifest shape

Each manifest records:

```text
schema version
stream path and SHA-256
source kind: generated | conformance | owned-disc
generator/oracle name, version, binary digest, and exact arguments
supported-subset expectations
machine-readable coded and presentation picture orders
ordered video-event and typed error evidence, including exact error position
explicit presentation-order classification for hashes and pixel metrics
picture count, dimensions, plane layout, and independent expected hashes
decoder-output digest, when retained as regression evidence
oracle identity, output digest, metrics, and exact command, when applicable
comparison classification: exact | oracle-pixel-metrics | conformance-tolerance | parser-only
licence/redistribution classification
```

Generated streams and manifests may run in public CI. Restricted vectors run only
in a separately provisioned job and must never be uploaded as artifacts.

## Manifest enforcement

The host manifest integration test requires exactly one schema-version-three
manifest for every tracked `.hex` or `.m2v` file under `generated/streams/` and
`generated/malformed/`. It verifies encoded-stream SHA-256 values, rejects
unknown or duplicate fields, checks referenced expected files, and validates
machine-readable coded/output order, presentation-order picture expectations,
ordered event evidence, typed error evidence, decoder observations, and
black-box oracle evidence separately. Schema versions one and two and their
legacy field aliases are rejected. New fixtures must pass this gate rather than
relying on an unvalidated descriptive record.

## Fuzzing

The isolated `fuzz/` package contains bounded libFuzzer targets for header
parsing and full supported progressive or interlaced frame I/P/B picture
decoding. Both compare
whole-input execution with one-byte and full-input-derived variable partitions,
so a change in ordered format, picture, or end events, picture hashes, metadata,
or error diagnostics is a failure in addition to crashes and panics.
Use `fuzz/prepare-corpus.sh` to materialize disposable binary seeds from the
checked-in fixtures. Corpus mutations and artifacts remain gitignored; record
bounded manual campaigns with a `Test:` trailer.
