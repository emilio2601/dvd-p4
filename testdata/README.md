# Test data layout

```text
generated/recipes/     reproducible, human-reviewable vector descriptions
generated/streams/     small redistributable project-generated streams
generated/malformed/   small negative fixtures
manifests/              source, tool, digest, layout, and expected-result records
expected/               small expected traces/hashes
restricted/             gitignored ISO or otherwise restricted inserts
oracle-cache/           disposable decoded output; gitignored
commercial/             owned-disc material; gitignored and never used in CI
```

The first generated cases should cover DC-only gray, independent Y/Cb/Cr values,
DC prediction across macroblocks, predictor reset across slices, sparse AC and
zigzag positions, EOB and escape values, macroblock quantizer changes, visible
cropping, consecutive pictures, and truncation at every syntax boundary.

Every valid stream is fed whole, one byte at a time, at every start-code split,
and through deterministic randomized chunk partitions. All modes must produce
the same ordered events and visible-plane hashes.

## Manifest schema

Tracked manifests use schema version 2. The principal digest fields have
deliberately distinct meanings:

- `stream_sha256` hashes the encoded elementary-stream bytes after decoding the
  fixture's storage encoding. Version 1 called this `decoded_stream_sha256`;
  the test-only reader continues to accept that name for version 1 records.
- `decoder_output_sha256` hashes all visible Y, Cb, and Cr picture samples
  emitted by the portable decoder, concatenated in decode order. It is a
  regression observation, not an independent expected-picture value.
- `expected_picture_sha256`, when present, is a comma-separated ordered list of
  independently derived visible-picture hashes. Its count must equal
  `picture_count`.
- `expected_final_picture_sha256`, when present, is an independently derived
  hash for only the final visible picture. Version 1 called this
  `expected_frame_sha256`.
- `oracle_output_sha256` hashes the black-box oracle's concatenated visible
  output, while `oracle_metrics` points to the separately recorded sample-level
  comparison. Neither is inferred from decoder output.

Schema version 2 also calls the number of decoded pictures `picture_count`;
the reader accepts version 1's `frame_count` alias. Oracle identity, version,
binary digest, exact command, output layout, comparison details, and metrics
remain separate required evidence fields for `oracle-pixel-metrics` records.
The manifest gate parses each metrics record and checks its picture count,
ordered plane rows, sample totals, and numeric field bounds against the manifest.
