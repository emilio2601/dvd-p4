# Test data layout

```text
generated/recipes/     reproducible, human-reviewable vector descriptions
generated/streams/     small redistributable project-generated streams
generated/malformed/   small negative fixtures
manifests/              provenance plus composable expected-evidence records
expected/               small expected traces and comparison metrics
restricted/             gitignored restricted inserts
oracle-cache/           disposable decoded output; gitignored
commercial/             owned-disc material; gitignored and never used in CI
```

Every successful sample-bearing fixture is decoded as whole input, bytewise,
around every start-code boundary, and through a deterministic input-derived
random partition. Each plan must produce the declared ordered events, frame
hashes, optional aggregate decoder digest, and dimensions.

## Manifest fields

Manifests have no schema version or comparison mode. Strict field and
cross-field validation rejects unknown, duplicate, incomplete, and inconsistent
facets.

Every record identifies the encoded stream and its digest, layout, current
supported-subset expectation, coded picture order, output frame order, frame
count, redistribution classification, and one tagged source kind:

- `source_kind=manual` requires `source_description`; `source_recipe` and
  `input_digest` are optional.
- `source_kind=tool-generated` requires generator name, version, executable
  SHA-256, exact arguments, and input digest.

Evidence is composable. `expected_trace` supplies a parser facet.
`expected_video_events` together with `expected_error` and its position supplies
a decoder-result facet. Sample evidence requires `visible_dimensions` and
`sample_evidence_order=presentation`; it may independently contain keyed frame
hashes and an aggregate decoder-output digest. Oracle evidence requires its
complete identity, command, output, metrics, and comparison-details fields.

Complete-frame identities use
`g<group-index>:<coding-type>:<temporal-reference>`, such as `g0:B:1`. Coded
fields append `:T` or `:B`; `g0:I:7:T,g0:P:7:B` assembles output frame
`g0:I:7`. `none` represents an empty order. Event tokens are `format`,
`frame:<identity>`, and either `stream-ended:sequence-end-code` or
`stream-ended:clean-eof`.

`expected_frame_sha256` is a comma-separated set of `identity@digest` entries.
It may cover any independently derived subset of output frames; identities make
it independent of list position. Hash only tightly packed visible Y rows, then
Cb rows, then Cr rows, excluding coded and stride padding. By contrast,
`decoder_output_sha256` is optional aggregate regression evidence over all
presentation-order visible frames. `oracle_output_sha256` and `oracle_metrics`
remain separate black-box evidence and are never inferred from decoder output.
