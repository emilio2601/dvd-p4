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

Tracked manifests use the single supported schema version 3. Complete-frame
identities use `g<group-index>:<coding-type>:<temporal-reference>`, for example
`g0:I:0` or `g0:B:1`. A coded field appends `:T` or `:B`, for example
`g0:I:7:T,g0:P:7:B`; this pair produces the complete I-frame identity
`g0:I:7`. `none` represents an empty order. The principal order and evidence
fields are:

- `coded_picture_order` records frame-picture or parity-qualified field-picture
  identities in elementary-stream coded order. `output_picture_order` records
  complete-frame identities in normative presentation order. Successful records
  must describe the same multiset after adjacent legal field pairs are assembled;
  malformed records may have parsed coded pictures but no emitted frames.
- `expected_video_events` records `format`, `picture:<identity>`, and `end`
  events in callback order. Parser-only records use `not-applicable` because
  their `expected_trace` describes header-parser events instead.
- `expected_error` and `expected_error_position` record a stable typed error
  path and absolute `byte:bit` position. Successful records use `none`;
  parser-only records use `not-applicable`.
- `picture_count` is the number of emitted picture events and may be zero for a
  malformed fixture.
- `sample_evidence_order=presentation` states explicitly that expected hashes,
  decoder and oracle output digests, and pixel metrics follow
  `output_picture_order`. Records without sample evidence use `not-applicable`.

The digest fields have deliberately distinct meanings:

- `stream_sha256` hashes the encoded elementary-stream bytes after decoding the
  fixture's storage encoding.
- `decoder_output_sha256` hashes all visible Y, Cb, and Cr picture samples
  emitted by the portable decoder, concatenated in presentation order. It is a
  regression observation, not an independent expected-picture value.
- `expected_picture_sha256`, when present, is a comma-separated ordered list of
  independently derived visible-picture hashes in `output_picture_order`. Its
  count must equal `picture_count`.
- `expected_final_picture_sha256`, when present, is an independently derived
  hash for only the final presented visible picture.
- `oracle_output_sha256` hashes the black-box oracle's concatenated visible
  presentation-order output, while `oracle_metrics` points to the separately
  recorded sample-level comparison. Neither is inferred from decoder output.

Oracle identity, version, binary digest, exact command, output layout,
comparison details, and metrics remain separate required evidence fields for
`oracle-pixel-metrics` records. The manifest gate parses each metrics record and
checks its presentation-order picture count, ordered plane rows, sample totals,
and numeric field bounds against the manifest.
